use super::*;
use crate::{
    app,
    cells::{repository::dataset_jobs::Split, runtime},
};
use cellule::sdk::ShutdownMode;

fn plan(repository: Uuid) -> Plan {
    Plan {
        target: Target {
            scope: Scope {
                repository,
                ownership_epoch: 1,
                placement_generation: 1,
            },
            split: Split {
                search: None,
                commit: "a".repeat(40),
                config: "default".into(),
                split: "train".into(),
            },
        },
        actor: Identity {
            issuer: "test".into(),
            subject: "owner".into(),
            name: "Owner".into(),
        },
        local: false,
        sql: "select sum(id) as n from data".into(),
        root: Artifact {
            digest: [1; 32],
            bytes: 64,
        },
        rows: 500,
        reductions: vec![("n".into(), Reduction::Add)],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_resumes_the_next_group_once_and_keeps_partial_rows_private() {
    let local = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let node = runtime::test_node(local.path(), address).await;
    let repository = Uuid::now_v7();
    node.client.initialize(repository).await.unwrap();
    let plan = plan(repository);
    let id = Uuid::now_v7();
    let scope = plan.target.scope;
    let send = |action| {
        node.client.command::<Change>(
            repository,
            app::mutation_identity().unwrap(),
            Command { scope, id, action },
        )
    };
    assert!(matches!(
        send(Action::Submit(Box::new(plan.clone())))
            .await
            .unwrap()
            .output,
        Outcome::Accepted
    ));
    let lease = Uuid::now_v7();
    assert!(matches!(
        send(Action::Claim { lease }).await.unwrap().output,
        Outcome::Claimed(_)
    ));
    let position = Position {
        page: 0,
        shard: 0,
        group: 64,
    };
    let finish = || Action::Complete {
        lease,
        next: Some(position),
        values: Batch::Scalar(vec![Some("123".into())]),
    };
    assert!(matches!(
        send(finish()).await.unwrap().output,
        Outcome::Accepted
    ));
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
    let node = runtime::test_node(local.path(), address).await;
    let send = |action| {
        node.client.command::<Change>(
            repository,
            app::mutation_identity().unwrap(),
            Command { scope, id, action },
        )
    };
    let status = || {
        node.client
            .query::<Inspect>(repository, None, (scope, id, plan.actor.clone()))
    };
    let view = status().await.unwrap().output.unwrap().view;
    assert_eq!(view.checkpoints, 1);
    assert_eq!((view.completed_lanes, view.total_lanes), (0, LANES));
    assert!(view.rows.is_none());
    assert!(matches!(
        send(finish()).await.unwrap().output,
        Outcome::Stale
    ));
    for lane in 0..LANES {
        let lease = Uuid::now_v7();
        let Outcome::Claimed(task) = send(Action::Claim { lease }).await.unwrap().output else {
            panic!("Missing claim")
        };
        assert_eq!(task.lane, lane);
        assert_eq!(
            task.start,
            if lane == 0 {
                position
            } else {
                Position::default()
            }
        );
        let value = (lane != 1).then(|| "10".into());
        assert!(matches!(
            send(Action::Complete {
                lease,
                next: None,
                values: Batch::Scalar(vec![value])
            })
            .await
            .unwrap()
            .output,
            Outcome::Accepted
        ));
    }
    let view = status().await.unwrap().output.unwrap().view;
    assert_eq!(view.rows.unwrap()[0]["n"].as_deref(), Some("143"));
    let saved = node
        .client
        .query::<History>(repository, None, (plan.target.clone(), plan.actor.clone()))
        .await
        .unwrap()
        .output;
    assert_eq!(saved[0].id, id);
    let mut stranger = plan.actor.clone();
    stranger.subject = "other".into();
    assert!(
        node.client
            .query::<History>(repository, None, (plan.target.clone(), stranger.clone()))
            .await
            .unwrap()
            .output
            .is_empty()
    );
    assert!(
        node.client
            .query::<Inspect>(repository, None, (scope, id, stranger))
            .await
            .unwrap()
            .output
            .is_none()
    );
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
}

#[test]
fn individually_valid_slices_cannot_publish_a_truncated_group_result() {
    let mut plan = plan(Uuid::now_v7());
    plan.reductions.push(("label".into(), Reduction::Group));
    let row = |i: usize| vec![Some("1".into()), Some(format!("{i:03}"))];
    let mut job = Job {
        id: Uuid::now_v7(),
        plan,
        values: Batch::Multiple {
            rows: (0..MAX_ROWS).map(row).collect(),
        },
        stripe_small_splits: true,
        lanes: Default::default(),
        publish: None,
        result: None,
        runs: Vec::new(),
        expires: None,
        checkpoints: 1,
        error: None,
    };
    let lease = Uuid::now_v7();
    job.apply(Action::Claim { lease }, 0).unwrap();
    let outcome = job
        .apply(
            Action::Complete {
                lease,
                next: None,
                values: Batch::Multiple {
                    rows: vec![row(MAX_ROWS)],
                },
            },
            1,
        )
        .unwrap();
    let view = job.view();
    assert!(matches!(outcome, Outcome::Spill));
    assert_eq!(view.state, "running");
    assert!(view.rows.is_none());
}

#[test]
fn takeover_and_cancellation_fence_late_completions() {
    let mut job = Job {
        id: Uuid::now_v7(),
        plan: plan(Uuid::now_v7()),
        values: Batch::Scalar(vec![None]),
        stripe_small_splits: true,
        lanes: Default::default(),
        publish: None,
        result: None,
        runs: Vec::new(),
        expires: None,
        checkpoints: 0,
        error: None,
    };
    let first = Uuid::now_v7();
    let next = Uuid::now_v7();
    let complete = |lease| Action::Complete {
        lease,
        next: None,
        values: Batch::Scalar(vec![Some("1".into())]),
    };
    job.apply(Action::Claim { lease: first }, 0).unwrap();
    job.apply(Action::Claim { lease: next }, LEASE_MS).unwrap();
    assert!(matches!(
        job.apply(complete(first), LEASE_MS).unwrap(),
        Outcome::Stale
    ));
    job.apply(Action::Cancel(job.plan.actor.clone()), LEASE_MS)
        .unwrap();
    assert!(matches!(
        job.apply(complete(next), LEASE_MS).unwrap(),
        Outcome::Stale
    ));
    assert!(job.view().rows.is_none());
}

#[test]
fn ordered_merge_preserves_exact_keys_null_placement_and_duplicates() {
    let ops = [(
        "key".into(),
        Reduction::Order {
            limit: Some(4),
            integer: true,
            asc: false,
            nulls_first: true,
        },
    )];
    let row = |n: i64| vec![Some(n.to_string())];
    let high = 9_007_199_254_740_993;
    let mut rows = vec![row(high - 1), row(-2)];
    merge(&ops, &mut rows, vec![row(high), row(high), vec![None]]).unwrap();
    assert_eq!(rows, [vec![None], row(high), row(high), row(high - 1)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancellation_after_reservation_fences_the_final_publisher() {
    let local = tempfile::tempdir().unwrap();
    let node = runtime::test_node(local.path(), "127.0.0.1:8789".parse().unwrap()).await;
    let repository = Uuid::now_v7();
    node.client.initialize(repository).await.unwrap();
    let mut plan = plan(repository);
    plan.reductions.push(("label".into(), Reduction::Group));
    let id = Uuid::now_v7();
    let scope = plan.target.scope;
    let send = |action| {
        node.client.command::<Change>(
            repository,
            app::mutation_identity().unwrap(),
            Command { scope, id, action },
        )
    };
    send(Action::Submit(Box::new(plan.clone()))).await.unwrap();
    for _ in 0..LANES {
        let lease = Uuid::now_v7();
        send(Action::Claim { lease }).await.unwrap();
        send(Action::Complete {
            lease,
            next: None,
            values: Batch::Multiple {
                rows: vec![vec![Some("1".into()), None]],
            },
        })
        .await
        .unwrap();
    }
    let lease = Uuid::now_v7();
    let Outcome::Claimed(task) = send(Action::Claim { lease }).await.unwrap().output else {
        panic!("missing publisher")
    };
    assert_eq!(task.publish.unwrap()[0][0].as_deref(), Some("3"));
    assert!(matches!(
        send(Action::Reserve { lease, bytes: 80 })
            .await
            .unwrap()
            .output,
        Outcome::Reserved
    ));
    send(Action::Cancel(plan.actor.clone())).await.unwrap();
    let object = Blob {
        lease,
        key: [1; 32],
        bytes: 80,
        rows: 1,
        preview: None,
    };
    assert!(matches!(
        send(Action::Publish(object)).await.unwrap().output,
        Outcome::Stale
    ));
    let result = node
        .client
        .query::<Inspect>(repository, None, (scope, id, plan.actor))
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(result.view.state, "cancelled");
    assert!(result.object.is_none());
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
}
