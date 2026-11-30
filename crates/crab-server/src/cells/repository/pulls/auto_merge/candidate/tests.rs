use super::*;
use crate::cells::repository::{RepositoryActor, worker_accounts};

async fn fixture() -> (
    std::sync::Arc<crate::server::Server>,
    crate::cells::RepositoryCell,
    Job,
) {
    let server = crate::tests::server::fixture().await;
    let repo = &server.repositories.values()[0];
    let cell = server.cells().unwrap().repository(repo.id).unwrap();
    let account = Uuid::now_v7();
    let attribution = RepositoryAuthor {
        issuer: "https://queue.test".into(),
        subject: "writer".into(),
        name: "Queue writer".into(),
    };
    let actor = RepositoryActor {
        authority: ActorAuthority::Account { account },
        attribution: attribution.clone(),
    };
    let opened = cell
        .client
        .command::<CreatePull>(
            &cell.target,
            crate::app::mutation_identity().unwrap(),
            CreatePullInput {
                code_owner_requests: Default::default(),
                metadata: Default::default(),
                draft: false,
                submission_id: *Uuid::now_v7().as_bytes(),
                author: actor,
                title: "Queued change".into(),
                body: String::new(),
                base_ref: "refs/heads/main".into(),
                base_oid: "a".repeat(40),
                head_ref: "refs/heads/change".into(),
                head_repository: None,
                head_oid: "b".repeat(40),
            },
        )
        .await
        .unwrap();
    assert!(matches!(opened.output, CreatePullOutcome::Created(_)));
    let job = Job {
        pull: 1,
        id: Uuid::now_v7(),
        account,
        actor: attribution,
        base_ref: "refs/heads/main".into(),
        head_ref: "refs/heads/change".into(),
        head_repository: None,
        head_oid: "b".repeat(40),
        tracked_head: None,
        initial_base_oid: "a".repeat(40),
        initial_version: 1,
        generation: 0,
        queue_method_revision: 0,
        comparison_revision: None,
        method: MergeMethod::MergeCommit,
        message: String::new(),
        when_ready: false,
        queue: None,
    };
    let armed = cell
        .client
        .command::<Edit>(
            &cell.target,
            crate::app::mutation_identity().unwrap(),
            Change::Arm {
                version: 1,
                job: Box::new(job),
                queue: true,
                configured_queue_required: true,
                ruleset_queue_required: false,
            },
        )
        .await
        .unwrap();
    assert!(matches!(armed.output, Outcome::Saved));
    let current = cell
        .client
        .query::<Get>(&cell.target, None, 1)
        .await
        .unwrap()
        .output
        .unwrap();
    (server, cell, current.job)
}

async fn command(cell: &crate::cells::RepositoryCell, change: Change) -> Outcome {
    cell.client
        .command::<Edit>(
            &cell.target,
            crate::app::mutation_identity().unwrap(),
            change,
        )
        .await
        .unwrap()
        .output
}

fn test(job: &Job, request: Uuid) -> QueueTest {
    QueueTest {
        request_id: request,
        version: 1,
        base_oid: job.initial_base_oid.clone(),
        previous_oid: None,
        order_revision: 0,
    }
}

fn pin_input(repository: Uuid, job: &Job) -> Input {
    let test = job.queue.as_ref().unwrap().testing.as_ref().unwrap();
    let intent = Intent {
        placement_generation: 1,
        request: test.request_id,
        version: test.version,
        base: test.base_oid.clone(),
        head: job.head_oid.clone(),
        previous: test.previous_oid.clone(),
        method: job.method,
        order_revision: test.order_revision,
    };
    Input {
        pull: job.pull,
        job: job.id,
        plan: plan_id(repository, job.account, job.pull, job.id, &intent).unwrap(),
        intent,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn new_native_tests_pin_one_exact_account_owned_semantic_intent() {
    let (server, cell, job) = fixture().await;
    let attempt = test(&job, Uuid::now_v7());
    let saved = command(
        &cell,
        Change::Test {
            pull: job.pull,
            id: job.id,
            attempt: attempt.clone(),
            configured_queue_required: true,
            ruleset_queue_required: false,
        },
    )
    .await;
    assert!(matches!(saved, Outcome::Saved));
    let captured = cell
        .client
        .query::<Get>(&cell.target, None, job.pull)
        .await
        .unwrap()
        .output
        .unwrap()
        .job;
    let mut reordered = captured.clone();
    reordered.queue.as_mut().unwrap().sequence += 1;
    reordered.queue.as_mut().unwrap().priority = true;
    assert!(same_capture(&captured, &reordered));
    reordered.account = Uuid::now_v7();
    assert!(!same_capture(&captured, &reordered));
    let repository = server.repositories.values()[0].id;
    let input = pin_input(repository, &captured);
    assert!(matches!(
        command(&cell, Change::PinCandidate(input.clone())).await,
        Outcome::Saved
    ));
    assert!(matches!(
        command(&cell, Change::PinCandidate(input.clone())).await,
        Outcome::Saved
    ));
    assert!(matches!(
        command(
            &cell,
            Change::Test {
                pull: job.pull,
                id: job.id,
                attempt,
                configured_queue_required: true,
                ruleset_queue_required: false
            }
        )
        .await,
        Outcome::Saved
    ));
    // A transport retry cannot reinterpret the captured request after pinning.
    let mut changed = input.clone();
    changed.intent.placement_generation += 1;
    changed.plan = plan_id(repository, job.account, job.pull, job.id, &changed.intent).unwrap();
    assert!(matches!(
        command(&cell, Change::PinCandidate(changed)).await,
        Outcome::Changed
    ));
    assert!(matches!(
        command(&cell, Change::PinCandidate(input.clone())).await,
        Outcome::Saved
    ));
    assert_ne!(
        input.plan,
        plan_id(repository, Uuid::now_v7(), job.pull, job.id, &input.intent).unwrap()
    );
    assert_eq!(
        cell.client
            .query::<Get>(&cell.target, None, job.pull)
            .await
            .unwrap()
            .output
            .unwrap()
            .job,
        captured
    );
    crate::tests::server::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_test_replay_or_replacement_cannot_mint_freshness_and_stop_preserves_source() {
    use worker_accounts::{
        Kind, Query,
        tests::{Raw, Seed, SeedInput},
    };
    let (server, cell, mut job) = fixture().await;
    let attempt = test(&job, Uuid::now_v7());
    job.queue.as_mut().unwrap().testing = Some(attempt.clone());
    let raw = serde_json::to_value(&job).unwrap();
    cell.client
        .command::<Seed>(
            &cell.target,
            crate::app::mutation_identity().unwrap(),
            SeedInput {
                kind: Kind::ActiveMerge,
                rows: vec![(job.pull, raw.clone())],
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        command(
            &cell,
            Change::CheckCandidate {
                pull: job.pull,
                id: job.id
            }
        )
        .await,
        Outcome::CandidateNeedsConfirmation
    ));
    for test in [attempt, test(&job, Uuid::now_v7())] {
        assert!(matches!(
            command(
                &cell,
                Change::Test {
                    pull: job.pull,
                    id: job.id,
                    attempt: test,
                    configured_queue_required: true,
                    ruleset_queue_required: false
                }
            )
            .await,
            Outcome::CandidateNeedsConfirmation
        ));
    }
    let repository = server.repositories.values()[0].id;
    assert!(matches!(
        command(&cell, Change::PinCandidate(pin_input(repository, &job))).await,
        Outcome::CandidateNeedsConfirmation
    ));
    let unchanged = cell
        .client
        .query::<Raw>(
            &cell.target,
            None,
            Query {
                kind: Kind::ActiveMerge,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(unchanged, vec![raw.clone()]);
    assert!(matches!(
        command(
            &cell,
            Change::Disarm {
                pull: job.pull,
                id: job.id,
                reason: Stop::RequirementsChanged,
                front_revision: None
            }
        )
        .await,
        Outcome::Saved
    ));
    let stopped = cell
        .client
        .query::<Raw>(
            &cell.target,
            None,
            Query {
                kind: Kind::StoppedMerge,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0]["job"], raw);
    assert_eq!(stopped[0]["stopped"], "requirements_changed");
    crate::tests::server::close(&server).await;
}
