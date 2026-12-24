use super::{application::MutationIdentity, repository::*, *};
use cellar::sdk::{NodeOutcome, ShutdownMode};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use uuid::Uuid;

fn lose_responses(remaining: Arc<AtomicUsize>) -> Arc<dyn cellar::sdk::Application> {
    let application = application::compiled(None).unwrap();
    let cells = application.clone();
    let mut registry = cellar::sdk::Registry::new(move |context, invocation| {
        let application = application.clone();
        let remaining = remaining.clone();
        Box::pin(async move {
            // Lose the reply after the actual Cell and its output durability gate
            // succeed. A retry must recover the receipt, not apply another write.
            let output = application.invoke(context.clone(), invocation).await?;
            let lose_response = remaining
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |value| {
                    value.checked_sub(1)
                })
                .is_ok();
            if lose_response {
                return Ok(cellar::sdk::Output::Http(
                    cellar::sdk::http::Response::new(503, "response lost", vec![])
                        .into_http(&context)?,
                ));
            }
            Ok(output)
        })
    });
    for &(_, class) in runtime::CELL_BINDINGS {
        let cells = cells.clone();
        registry = registry
            .cell(class, move |context, identity| {
                cells.create_cell(context, identity)
            })
            .unwrap();
    }
    Arc::new(registry)
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_mutation_response_replays_the_durable_receipt_once() {
    for lost in [1, 3] {
        let local = tempfile::TempDir::new().unwrap();
        let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let remaining = Arc::new(AtomicUsize::new(0));
        let started = runtime::test_node_with_application(
            local.path(),
            public.local_addr().unwrap(),
            lose_responses(remaining.clone()),
        )
        .await;
        let repository = Uuid::now_v7();
        started.client.initialize(repository).await.unwrap();
        let request = identity();
        remaining.store(lost, Ordering::SeqCst);
        let result = started
            .client
            .command::<CreateIssue>(&repository, request, issue())
            .await;
        if lost == 1 {
            assert!(result.is_ok(), "lost reply was not recovered: {result:?}");
        } else {
            assert!(matches!(&result, Err(Error::Pending { .. })), "{result:?}");
            assert_eq!(
                remaining.load(Ordering::SeqCst),
                1,
                "retry must stop after two attempts"
            );
        }
        remaining.store(0, Ordering::SeqCst);
        let replayed = started
            .client
            .command::<CreateIssue>(&repository, request, issue())
            .await
            .unwrap();
        if let Ok(created) = result {
            assert_eq!(created, replayed);
        }
        assert_eq!(replayed.receipt.revision, 1);
        assert!(
            matches!(replayed.output, CreateIssueOutcome::Created(ref record) if record.number == 1)
        );
        assert!(
            started
                .client
                .query::<GetIssue>(&repository, Some(replayed.receipt), 2)
                .await
                .unwrap()
                .output
                .is_none()
        );
        stop(started.node).await;
    }
}

fn identity() -> MutationIdentity {
    let now = unix_now_ms().unwrap();
    MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: now,
        expires_at_ms: now + 60_000,
    }
}

fn issue() -> CreateIssueInput {
    CreateIssueInput {
        metadata: Default::default(),
        submission_id: [1; 16],
        author: RepositoryAuthor {
            issuer: "https://identity.test".into(),
            subject: "alice".into(),
            name: "Alice".into(),
        },
        title: "Durable Cellar issue".into(),
        body: "Survives a complete node restart".into(),
    }
}

async fn stop(node: cellar::sdk::Node) {
    let NodeOutcome::Stopped(report) = node.shutdown(ShutdownMode::Preserve).await.unwrap() else {
        panic!("Cellar did not stop");
    };
    assert!(
        report.cells_drained
            && report.ingress_drained
            && report.application_work_drained
            && !report.drain_timed_out,
        "{report:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn repository_mutation_replay_survives_cellar_restart() {
    let local = tempfile::TempDir::new().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let repository = Uuid::now_v7();
    let started = runtime::test_node(local.path(), public.local_addr().unwrap()).await;
    let cell = started.client.repository(repository).unwrap();
    cell.client.initialize(repository).await.unwrap();
    let request = identity();
    let created = cell
        .client
        .command::<CreateIssue>(&repository, request, issue())
        .await
        .unwrap();
    let CreateIssueOutcome::Created(record) = &created.output else {
        panic!("issue was not created");
    };
    assert_eq!(record.number, 1);
    stop(started.node).await;
    let restored = runtime::test_node(local.path(), public.local_addr().unwrap()).await;
    let cell = restored.client.repository(repository).unwrap();
    let replayed = cell
        .client
        .command::<CreateIssue>(&repository, request, issue())
        .await
        .unwrap();
    assert_eq!(replayed.receipt, created.receipt);
    assert_eq!(replayed.output, created.output);
    let read = cell
        .client
        .query::<GetIssue>(&repository, Some(created.receipt), 1)
        .await
        .unwrap();
    assert_eq!(read.output.as_ref(), Some(record.as_ref()));
    stop(restored.node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn request_identity_cannot_replay_another_payload() {
    let local = tempfile::TempDir::new().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let started = runtime::test_node(local.path(), public.local_addr().unwrap()).await;
    let repository = Uuid::now_v7();
    let cell = started.client.repository(repository).unwrap();
    cell.client.initialize(repository).await.unwrap();
    let request = identity();
    cell.client
        .command::<CreateIssue>(&repository, request, issue())
        .await
        .unwrap();
    let mut changed = issue();
    changed.title = "Different content".into();
    assert!(matches!(
        cell.client
            .command::<CreateIssue>(&repository, request, changed)
            .await,
        Err(Error::RequestConflict)
    ));
    stop(started.node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_blocks_fresh_writes_but_preserves_receipt_replay() {
    let local = tempfile::TempDir::new().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let started = runtime::test_node(local.path(), public.local_addr().unwrap()).await;
    let repository = Uuid::now_v7();
    let cell = started.client.repository(repository).unwrap();
    cell.client.initialize(repository).await.unwrap();
    let request = identity();
    let created = cell
        .client
        .command::<CreateIssue>(&repository, request, issue())
        .await
        .unwrap();
    cell.client
        .command::<ReplaceRepositoryLifecycle>(
            &repository,
            identity(),
            ReplaceRepositoryLifecycleInput {
                expected_version: 0,
                archived: true,
            },
        )
        .await
        .unwrap();
    let replayed = cell
        .client
        .command::<CreateIssue>(&repository, request, issue())
        .await
        .unwrap();
    assert_eq!(replayed.output, created.output);
    let fresh = cell
        .client
        .command::<CreateIssue>(&repository, identity(), issue())
        .await
        .unwrap();
    assert_eq!(fresh.output, CreateIssueOutcome::Archived);
    stop(started.node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_archive_and_duplicate_mutations_keep_their_decisions_after_restart() {
    let local = tempfile::TempDir::new().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let repository = Uuid::now_v7();
    let principal = crate::auth::Identity {
        issuer: "https://identity.test".into(),
        subject: "alice".into(),
        name: "Alice".into(),
    };
    let started = runtime::test_node(local.path(), public.local_addr().unwrap()).await;
    started
        .client
        .repository(repository)
        .unwrap()
        .client
        .initialize(repository)
        .await
        .unwrap();
    let recorded = crate::tests::archive::run(&started.client, repository, &principal).await;
    stop(started.node).await;
    let restored = runtime::test_node(local.path(), public.local_addr().unwrap()).await;
    crate::tests::archive::verify_recovered(&restored.client, repository, &recorded).await;
    stop(restored.node).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloned_clients_share_native_admission_closure() {
    let directory = tempfile::TempDir::new().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let started = runtime::test_node(directory.path(), public.local_addr().unwrap()).await;
    let repository = Uuid::now_v7();
    started.client.initialize(repository).await.unwrap();
    let cloned = started.client.as_ref().clone();
    cloned.close_admission();
    assert!(started.client.is_closed());
    assert!(matches!(
        started.client.query::<GetIssue>(&repository, None, 1).await,
        Err(Error::Unavailable)
    ));
    stop(started.node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn action_submission_recovers_the_same_queued_attempt_after_lost_replies_and_restart() {
    use crate::cells::actions::Inspect;
    use crate::cells::repository::actions::{Admit, Binding, Decision, Intent, Lookup, Submission};
    let local = tempfile::tempdir().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = public.local_addr().unwrap();
    let remaining = Arc::new(AtomicUsize::new(0));
    let node = runtime::test_node_with_application(
        local.path(),
        address,
        lose_responses(remaining.clone()),
    )
    .await;
    let repository = Uuid::now_v7();
    node.client.initialize(repository).await.unwrap();
    let binding = Binding {
        actor: directory::IdentityKey {
            issuer: "urn:crab:test".into(),
            subject: "alice".into(),
        },
        repository,
        owner_epoch: 1,
        submission: Uuid::now_v7(),
        fingerprint: "a".repeat(64),
    };
    let source =
        "on: workflow_dispatch\njobs: {build: {runs-on: ubuntu-latest, steps: [{run: echo hi}]}}";
    let intent = || Intent {
        short_queue: true,
        short_source: false,
        binding: binding.clone(),
        generation: 1,
        head: ("refs/heads/main".into(), "a".repeat(40)),
        paths: [".github/workflows/ci.yml".into()].into(),
        reference: "refs/heads/main".into(),
        path: ".github/workflows/ci.yml".into(),
        commit: "a".repeat(40),
        revision: None,
        plan: crate::actions::plan::fixture(source).unwrap(),
        full_name: "team/private".into(),
    };
    let proof = || Admit {
        binding: binding.clone(),
        commit: "a".repeat(40),
        transaction: "b".repeat(64),
    };
    let reserved = node
        .client
        .command::<crate::cells::repository::actions::Reserve>(repository, identity(), intent())
        .await
        .unwrap();
    assert!(matches!(reserved.output, Decision::Reserved(_)));
    let mut wrong = proof();
    wrong.commit = "c".repeat(40);
    assert!(matches!(
        node.client
            .command::<Admit>(repository, identity(), wrong)
            .await
            .unwrap()
            .output,
        Decision::Conflict
    ));
    assert!(matches!(
        node.client
            .query::<Submission>(repository, None, binding.clone())
            .await
            .unwrap()
            .output,
        Some(Decision::Reserved(_))
    ));
    remaining.store(2, Ordering::SeqCst);
    assert!(matches!(
        node.client
            .command::<Admit>(repository, identity(), proof())
            .await,
        Err(Error::Pending { .. })
    ));
    let Some(Decision::Accepted(run)) = node
        .client
        .query::<Submission>(repository, None, binding.clone())
        .await
        .unwrap()
        .output
    else {
        panic!("missing submission")
    };
    stop(node.node).await;
    let restored = runtime::test_node_with_application(
        local.path(),
        address,
        lose_responses(remaining.clone()),
    )
    .await;
    let Decision::Accepted(replayed) = restored
        .client
        .command::<Admit>(repository, identity(), proof())
        .await
        .unwrap()
        .output
    else {
        panic!("missing replay")
    };
    assert_eq!(replayed, run);
    let run = *run;
    let mut altered = proof();
    altered.binding.actor.subject = "another".into();
    assert!(matches!(
        restored
            .client
            .command::<Admit>(repository, identity(), altered)
            .await
            .unwrap()
            .output,
        Decision::Conflict
    ));
    tokio::time::timeout(std::time::Duration::from_secs(45), async {
        loop {
            let row = restored
                .client
                .query::<Lookup>(repository, None, run.key.run)
                .await
                .unwrap()
                .output
                .unwrap();
            if !row.pending {
                assert_eq!(row.permitted, [0].into());
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
    })
    .await
    .unwrap();
    // Lose each run-detail reply after the real owner has produced it.
    // Neither read can start a second attempt or change its permit set.
    remaining.store(1, Ordering::SeqCst);
    let row = restored
        .client
        .query::<Lookup>(repository, None, run.key.run)
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(row.run, run);
    assert_eq!(row.permitted, [0].into());
    remaining.store(1, Ordering::SeqCst);
    let view = restored
        .client
        .query::<Inspect>(Address::ActionRun(run.key), None, run.clone())
        .await
        .unwrap()
        .output;
    assert_eq!(view.jobs[0].state, "queued");
    // Wait for the Repository's terminal receipt, which commits with the
    // quota release. Observing a timeout on the run alone would miss lost delivery.
    tokio::time::timeout(std::time::Duration::from_secs(75), async {
        loop {
            let row = restored
                .client
                .query::<Lookup>(repository, None, run.key.run)
                .await
                .unwrap()
                .output
                .unwrap();
            if row.finished() {
                assert!(row.permitted.is_empty());
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    })
    .await
    .unwrap();
    let expired = restored
        .client
        .query::<Inspect>(Address::ActionRun(run.key), None, run)
        .await
        .unwrap()
        .output;
    assert_eq!(expired.status, "timed_out");
    assert_eq!(expired.jobs[0].state, "timed_out");
    stop(restored.node).await;
}

async fn submit(
    client: &CellClient,
    repository: Uuid,
    source: &str,
) -> crate::cells::repository::actions::Entry {
    use crate::cells::repository::actions::{Admit, Binding, Decision, Intent, Lookup};
    use std::time::Duration;
    let intent = Intent {
        short_queue: false,
        short_source: false,
        binding: Binding {
            actor: directory::IdentityKey {
                issuer: "urn:crab:test".into(),
                subject: "alice".into(),
            },
            repository,
            owner_epoch: 1,
            submission: Uuid::now_v7(),
            fingerprint: "b".repeat(64),
        },
        generation: 1,
        head: ("refs/heads/main".into(), "a".repeat(40)),
        paths: [".github/workflows/ci.yml".into()].into(),
        reference: "refs/heads/main".into(),
        path: ".github/workflows/ci.yml".into(),
        commit: "a".repeat(40),
        revision: None,
        plan: crate::actions::plan::fixture(source).unwrap(),
        full_name: "team/private".into(),
    };
    let proof = Admit {
        binding: intent.binding.clone(),
        commit: intent.commit.clone(),
        transaction: "c".repeat(64),
    };
    let reserved = client
        .command::<crate::cells::repository::actions::Reserve>(repository, identity(), intent)
        .await
        .unwrap();
    assert!(matches!(reserved.output, Decision::Reserved(_)));
    let Decision::Accepted(run) = client
        .command::<Admit>(repository, identity(), proof)
        .await
        .unwrap()
        .output
    else {
        panic!("admission rejected")
    };
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let row = client
                .query::<Lookup>(repository, None, run.key.run)
                .await
                .unwrap()
                .output
                .unwrap();
            if !row.pending {
                break row;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn repository_permits_survive_restart_and_rotate_after_job_replacement() {
    use crate::cells::actions::Inspect;
    use crate::cells::repository::actions::{CancelRun, Lookup};
    use std::time::Duration;
    let local = tempfile::tempdir().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = public.local_addr().unwrap();
    let node = runtime::test_node(local.path(), address).await;
    let repository = Uuid::now_v7();
    node.client.initialize(repository).await.unwrap();
    let received = async |client: &CellClient,
                          entry: &crate::cells::repository::actions::Entry,
                          job: usize| {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let view = client
                    .query::<Inspect>(Address::ActionRun(entry.run.key), None, entry.run.clone())
                    .await
                    .unwrap();
                if view.output.permits.contains(&job) {
                    return view.receipt.revision;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap()
    };
    let single =
        "on: workflow_dispatch\njobs: {work: {runs-on: ubuntu-latest, steps: [{run: echo hi}]}}";
    let matrix = submit(
        &node.client,
        repository,
        r#"on: workflow_dispatch
jobs:
  build:
    runs-on: ubuntu-latest
    strategy:
      max-parallel: 1
      matrix: {variant: [a, b]}
    concurrency: 'build-${{ matrix.variant }}'
    steps: [{run: echo hi}]
"#,
    )
    .await;
    assert_eq!(matrix.permitted, [0].into());
    let second = submit(&node.client, repository, single).await;
    assert_eq!(second.permitted, [0].into());
    let waiting = submit(&node.client, repository, single).await;
    assert!(waiting.permitted.is_empty());
    let revision = received(&node.client, &matrix, 0).await;
    received(&node.client, &second, 0).await;
    use crate::cells::repository::actions::permits::{
        Active, Assignment, Evidence, ExecutorPermit, Receipt,
    };
    use cellar::sdk::containers::{SandboxAllocation, SandboxAllocationState};
    let assignment = Assignment {
        run: matrix.run.clone(),
        job: 0,
        executor: "a".repeat(64),
        manifest: "b".repeat(64),
    };
    let update = async |client: &CellClient, assignment: Assignment, evidence| {
        client
            .command::<ExecutorPermit>(
                repository,
                identity(),
                ExecutorPermit {
                    assignment,
                    evidence,
                },
            )
            .await
    };
    let lookup = async |client: &CellClient| {
        client
            .query::<Lookup>(repository, None, matrix.run.key.run)
            .await
            .unwrap()
            .output
            .unwrap()
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while lookup(&node.client).await.grant_at.is_some() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let Receipt::Reserve(name) = update(&node.client, assignment.clone(), Evidence::Open)
        .await
        .unwrap()
        .output
    else {
        panic!("missing reservation");
    };
    assert_eq!(
        update(&node.client, assignment.clone(), Evidence::Open)
            .await
            .unwrap()
            .output,
        Receipt::Reconcile(name.clone())
    );
    let mut allocation = SandboxAllocation {
        name,
        parent_incarnation: "e".repeat(32),
        generation: 1,
        revision: 2,
        binding: "SANDBOXES".into(),
        parameters_digest: "c".repeat(64),
        execution_name: format!("sandbox-{}", "f".repeat(64)),
        execution_scope: format!("Sandbox:sandbox-{}", "f".repeat(64)),
        state: SandboxAllocationState::Ready,
    };
    for (generation, binding) in [(2, "SANDBOXES"), (1, "OTHER")] {
        let replacement = SandboxAllocation {
            generation,
            binding: binding.into(),
            ..allocation.clone()
        };
        assert!(matches!(
            update(
                &node.client,
                assignment.clone(),
                Evidence::Catalog(replacement)
            )
            .await,
            Err(Error::RequestConflict)
        ));
    }
    update(
        &node.client,
        assignment.clone(),
        Evidence::Catalog(allocation.clone()),
    )
    .await
    .unwrap();
    stop(node.node).await;
    let restored = runtime::test_node(local.path(), address).await;
    let client = &restored.client;
    let permits = async |id| {
        client
            .query::<Lookup>(repository, None, id)
            .await
            .unwrap()
            .output
            .unwrap()
            .permitted
    };
    assert_eq!(permits(matrix.run.key.run).await, [0].into());
    assert_eq!(received(client, &matrix, 0).await, revision);
    let deliver = async |jobs| {
        client
            .command::<crate::cells::actions::Grant>(
                Address::ActionRun(matrix.run.key),
                identity(),
                crate::cells::actions::Grant {
                    run: matrix.run.clone(),
                    jobs,
                },
            )
            .await
    };
    // Domain replay with a fresh transport ID cannot charge twice or
    // allocate a blocked leg, even after the receiving Cell restarts.
    assert_eq!(
        deliver([0].into()).await.unwrap().receipt.revision,
        revision
    );
    assert!(matches!(
        deliver([0, 1].into()).await,
        Err(Error::RequestConflict)
    ));
    let replace = |group: &str| {
        let policy = format!("{{group: {group}, cancel-in-progress: true}}");
        single.replace("work: {", &format!("work: {{concurrency: {policy}, "))
    };
    let replacement = submit(client, repository, &replace("build-a")).await;
    // The queue has cancelled the leg but a restarted executor still owns it.
    tokio::time::timeout(Duration::from_secs(10), async {
        while !permits(matrix.run.key.run).await.is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(lookup(client).await.executing, [0].into());
    let row = client
        .query::<Lookup>(repository, None, replacement.run.key.run)
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(row.behind(Some(0)), Some(matrix.run.key.run));
    let active = async || {
        client
            .query::<Active>(repository, None, matrix.run.clone())
            .await
            .unwrap()
            .output
    };
    let targets = active().await;
    let [target] = targets.as_slice() else {
        panic!("expected one charged target");
    };
    assert!(
        target.assignment == assignment && target.evidence == Evidence::Catalog(allocation.clone())
    );
    let mut stale = matrix.run.clone();
    stale.key.attempt += 1;
    assert!(matches!(
        client.query::<Active>(repository, None, stale).await,
        Err(Error::RequestConflict)
    ));
    allocation.revision += 1;
    allocation.state = SandboxAllocationState::Deleted;
    let mut other = allocation.clone();
    other.generation += 1;
    for evidence in [Evidence::Catalog(other), Evidence::NotStarted] {
        assert!(matches!(
            update(client, assignment.clone(), evidence).await,
            Err(Error::RequestConflict)
        ));
    }
    let mut changed = assignment.clone();
    changed.executor = "d".repeat(64);
    assert!(matches!(
        update(client, changed, Evidence::Catalog(allocation.clone())).await,
        Err(Error::RequestConflict)
    ));
    assert!(permits(waiting.run.key.run).await.is_empty());
    let release = async || {
        update(
            client,
            assignment.clone(),
            Evidence::Catalog(allocation.clone()),
        )
        .await
        .unwrap()
        .output
    };
    for _ in 0..2 {
        assert_eq!(release().await, Receipt::Recorded);
    }
    assert!(matches!(
        update(client, assignment.clone(), Evidence::Open).await,
        Err(Error::RequestConflict)
    ));
    assert!(lookup(client).await.executing.is_empty());
    assert!(active().await.is_empty());
    let wait_permit = async |id| {
        tokio::time::timeout(Duration::from_secs(20), async {
            while permits(id).await.is_empty() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap()
    };
    wait_permit(waiting.run.key.run).await;
    received(client, &waiting, 0).await;
    assert!(permits(replacement.run.key.run).await.is_empty());
    assert!(permits(matrix.run.key.run).await.is_empty());
    let inspect = async || {
        client
            .query::<Inspect>(Address::ActionRun(matrix.run.key), None, matrix.run.clone())
            .await
            .unwrap()
            .output
    };
    let view = inspect().await;
    assert_eq!(view.jobs[0].superseded_by, Some(replacement.run.key.run));
    assert_eq!(view.jobs[1].state, "queued");
    assert!(view.permits.is_empty());
    assert!(matches!(
        deliver([0].into()).await,
        Err(Error::RequestConflict)
    ));
    for run in [second.run, waiting.run] {
        client
            .command::<CancelRun>(
                repository,
                identity(),
                CancelRun {
                    attempt: 1,
                    repository,
                    owner_epoch: 1,
                    run: run.key.run,
                },
            )
            .await
            .unwrap();
    }
    wait_permit(matrix.run.key.run).await;
    wait_permit(replacement.run.key.run).await;
    assert_eq!(permits(matrix.run.key.run).await, [1].into());
    received(client, &matrix, 1).await;
    assert!(matches!(
        deliver([0].into()).await,
        Err(Error::RequestConflict)
    ));
    let last = submit(client, repository, &replace("build-b")).await;
    wait_permit(last.run.key.run).await;
    received(client, &last, 0).await;
    assert!(inspect().await.permits.is_empty());
    assert_eq!(
        inspect().await.jobs[1].superseded_by,
        Some(last.run.key.run)
    );
    // Both slots above are charged. Use another repository so both the
    // replacement and cleanup can acquire a slot regardless of alarm order.
    let other = Uuid::now_v7();
    client.initialize(other).await.unwrap();
    let cleanup = submit(
        client,
        other,
        r#"on: workflow_dispatch
jobs:
  build:
    runs-on: ubuntu-latest
    strategy: {matrix: {variant: [a, b]}}
    concurrency: 'build-${{ matrix.variant }}'
    steps: [{run: echo hi}]
  report:
    needs: build
    if: always() && needs.build.result == 'cancelled' && contains(needs.*.result, 'cancelled')
    runs-on: ubuntu-latest
    steps: [{run: echo cleanup}]
"#,
    )
    .await;
    received(client, &cleanup, 1).await;
    let prior = submit(client, other, &replace("build-a")).await;
    received(client, &prior, 0).await;
    let check = async || {
        client
            .query::<Inspect>(
                Address::ActionRun(cleanup.run.key),
                None,
                cleanup.run.clone(),
            )
            .await
            .unwrap()
            .output
    };
    assert_eq!(check().await.jobs[2].state, "blocked");
    client
        .command::<CancelRun>(
            other,
            identity(),
            CancelRun {
                attempt: 1,
                repository: other,
                owner_epoch: 1,
                run: prior.run.key.run,
            },
        )
        .await
        .unwrap();
    let newer = submit(client, other, &replace("build-b")).await;
    received(client, &newer, 0).await;
    received(client, &cleanup, 2).await;
    let final_view = check().await;
    assert_eq!(final_view.permits, [2].into());
    assert_eq!(final_view.jobs[2].state, "queued");
    assert!(matches!(
        client
            .command::<crate::cells::actions::Grant>(
                Address::ActionRun(cleanup.run.key),
                identity(),
                crate::cells::actions::Grant {
                    run: cleanup.run.clone(),
                    jobs: [1].into()
                }
            )
            .await,
        Err(Error::RequestConflict)
    ));
    stop(restored.node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_results_fence_replay_stop_siblings_and_promote_failure_cleanup() {
    exercise_signed_executor(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_lease_revokes_steps_and_results_but_holds_capacity_until_deletion() {
    exercise_signed_executor(true).await;
}

async fn exercise_signed_executor(expire: bool) {
    use crate::cells::{
        action_logs::Page,
        actions::{Inspect, PrepareStep},
        repository::actions::{
            Lookup,
            permits::{Assignment, Evidence, ExecutorPermit, Receipt},
            reports::Report,
        },
    };
    use cellar::sdk::containers::{SandboxAllocation, SandboxAllocationState};
    use ed25519_dalek::{Signer, SigningKey};
    use std::time::Duration;
    let local = tempfile::tempdir().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = public.local_addr().unwrap();
    let node = runtime::test_node(local.path(), address).await;
    let repository = Uuid::now_v7();
    let client = &node.client;
    client.initialize(repository).await.unwrap();
    let row = submit(
        client,
        repository,
        r#"on: workflow_dispatch
jobs:
  build:
    runs-on: ubuntu-latest
    strategy: {matrix: {index: [1, 2]}}
    steps:
      - run: echo test
      - if: failure()
        run: echo ${{ matrix.index }}-${{ runner.os }}
  cleanup:
    needs: build
    if: failure() && needs.build.result == 'failure'
    runs-on: ubuntu-latest
    steps: [{run: echo cleanup}]
"#,
    )
    .await;
    let lookup = async || {
        client
            .query::<Lookup>(repository, None, row.run.key.run)
            .await
            .unwrap()
            .output
            .unwrap()
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        while lookup().await.grant_at.is_some() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(lookup().await.permitted, [0, 1].into());
    let signer = SigningKey::from_bytes(&[7; 32]);
    let assignment = Assignment {
        run: row.run.clone(),
        job: 0,
        executor: blake3::Hash::from_bytes(signer.verifying_key().to_bytes()).to_string(),
        manifest: "e".repeat(64),
    };
    let observe = async |evidence| {
        client
            .command::<ExecutorPermit>(
                repository,
                identity(),
                ExecutorPermit {
                    assignment: assignment.clone(),
                    evidence,
                },
            )
            .await
            .unwrap()
            .output
    };
    let Receipt::Reserve(name) = observe(Evidence::Open).await else {
        panic!("missing grant")
    };
    let mut allocation = SandboxAllocation {
        name,
        parent_incarnation: "b".repeat(32),
        generation: 1,
        revision: 2,
        binding: "SANDBOXES".into(),
        parameters_digest: "a".repeat(64),
        execution_name: format!("sandbox-{}", "e".repeat(64)),
        execution_scope: format!("Sandbox:sandbox-{}", "e".repeat(64)),
        state: SandboxAllocationState::Ready,
    };
    let mut reserved = allocation.clone();
    reserved.state = SandboxAllocationState::Reserved;
    reserved.revision = 1;
    assert_eq!(
        observe(Evidence::Catalog(reserved)).await,
        Receipt::Recorded
    );
    let evidence = Evidence::Catalog(allocation.clone());
    assert_eq!(observe(evidence.clone()).await, Receipt::Recorded);
    let permit = ExecutorPermit {
        assignment: assignment.clone(),
        evidence,
    };
    let prepare = async || {
        client
            .query::<PrepareStep>(
                Address::ActionRun(row.run.key),
                None,
                PrepareStep {
                    run: row.run.clone(),
                    job: 0,
                    step: 1,
                    observation: crate::actions::plan::Observation {
                        failed: true,
                        runner: [("os".into(), "Linux".into())].into(),
                        ..Default::default()
                    },
                },
            )
            .await
    };
    assert_eq!(
        prepare().await.unwrap().output.unwrap()["run"],
        "echo 1-Linux"
    );
    let signed = |sequence, result| {
        let mut report = Report {
            valid_until_ms: unix_now_ms().unwrap()
                + if expire && sequence == 1 {
                    2000
                } else {
                    60_000
                },
            assignment: assignment.clone(),
            sequence,
            result,
            caches: Vec::new(),
            signature: vec![],
        };
        report.signature = signer
            .sign(&report.message(&permit).unwrap())
            .to_bytes()
            .to_vec();
        report
    };
    let send = async |report| {
        client
            .command::<Report>(repository, identity(), report)
            .await
    };
    let mut altered = signed(1, None);
    altered.result = Some(Default::default());
    assert!(matches!(send(altered).await, Err(Error::RequestConflict)));
    assert!(send(signed(1, None)).await.unwrap().output.is_some());
    assert!(matches!(
        send(signed(1, None)).await,
        Err(Error::RequestConflict)
    ));
    if expire {
        tokio::time::timeout(Duration::from_secs(15), async {
            while lookup().await.permitted.contains(&0) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        // The job printed nothing, and no host is left to say why it ended.
        let page = Page {
            run: row.run.clone(),
            job: "build[0]".into(),
            cursor: 0,
        };
        let log = client
            .query::<Page>(Address::ActionRun(row.run.key), None, page)
            .await
            .unwrap()
            .output;
        assert_eq!(
            serde_json::to_value(log).unwrap()["value"]["open"]["stderr"]["lines"],
            serde_json::json!(["Error: The runner lost its connection to Crab."])
        );
        assert!(matches!(
            send(signed(2, None)).await,
            Err(Error::RequestConflict)
        ));
        assert!(matches!(
            send(signed(2, Some(Default::default()))).await,
            Err(Error::RequestConflict)
        ));
    } else {
        let failure = crate::actions::plan::Outcome {
            failed: true,
            ..Default::default()
        };
        assert!(
            send(signed(2, Some(failure)))
                .await
                .unwrap()
                .output
                .is_none()
        );
        assert!(matches!(
            send(signed(3, None)).await,
            Err(Error::RequestConflict)
        ));
        let view = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let view = client
                    .query::<Inspect>(Address::ActionRun(row.run.key), None, row.run.clone())
                    .await
                    .unwrap()
                    .output;
                if view.permits.contains(&2) {
                    break view;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            view.jobs
                .iter()
                .map(|j| j.state.as_str())
                .collect::<Vec<_>>(),
            ["failure", "cancelled", "queued"]
        );
        assert_eq!(view.permits, [2].into());
    }
    assert!(matches!(prepare().await, Err(Error::RequestConflict)));
    assert_eq!(lookup().await.executing, [0].into());
    let before = serde_json::to_value(lookup().await.timings).unwrap();
    assert!(before["0"]["started_ms"].is_i64());
    assert!(before["0"]["finished_ms"].is_null());
    allocation.revision += 1;
    allocation.state = SandboxAllocationState::Deleted;
    assert_eq!(
        observe(Evidence::Catalog(allocation)).await,
        Receipt::Recorded
    );
    assert!(lookup().await.executing.is_empty());
    let after = serde_json::to_value(lookup().await.timings).unwrap();
    assert_eq!(after["0"]["started_ms"], before["0"]["started_ms"]);
    assert!(
        after["0"]["finished_ms"].as_i64().unwrap() >= before["0"]["started_ms"].as_i64().unwrap()
    );
    stop(node.node).await;
}

type OpenBatch = (
    Vec<String>,
    Option<cellar::sdk::containers::SandboxParentState>,
);

fn watch_opens(
    executor: Arc<enrollment::Enrollment>,
    observed: tokio::sync::mpsc::Sender<OpenBatch>,
) -> Arc<dyn cellar::sdk::Application> {
    let (source_work, _receiver) = tokio::sync::mpsc::channel(1);
    let host = application::RepositoryHost {
        publications: Default::default(),
        executor: Some(executor),
        node: application::OwnerNode {
            name: "runner".into(),
            advertise: "localhost".into(),
            generation: "1".into(),
        },
        source_work,
    };
    let cells = application::compiled(Some(Arc::new(host))).unwrap();
    let forward = cells.clone();
    let mut registry =
        cellar::sdk::Registry::new(move |context, event| forward.clone().invoke(context, event));
    for &(_, class) in runtime::CELL_BINDINGS {
        let cells = cells.clone();
        let observed = observed.clone();
        registry = registry
            .cell(class, move |context, identity| {
                let cell = cells.create_cell(context, identity)?;
                if class == super::actions::CLASS {
                    Ok(Arc::new(WatchOpen {
                        cell,
                        observed: observed.clone(),
                    }))
                } else {
                    Ok(cell)
                }
            })
            .unwrap();
    }
    Arc::new(registry)
}

// Observe the real ActionRun alarm after it returns. A Repository claim
// alone cannot distinguish a crash before open from a lost reservation.
struct WatchOpen {
    cell: Arc<dyn cellar::sdk::Cell>,
    observed: tokio::sync::mpsc::Sender<OpenBatch>,
}

impl cellar::sdk::Cell for WatchOpen {
    fn invoke(
        self: Arc<Self>,
        context: cellar::sdk::Context,
        event: cellar::sdk::Invocation,
    ) -> cellar::sdk::HandlerFuture<cellar::sdk::Output> {
        use cellar::sdk::containers::SandboxCatalog;
        Box::pin(async move {
            let alarm = matches!(event, cellar::sdk::Invocation::Alarm { .. });
            let output = self.cell.clone().invoke(context.clone(), event).await?;
            if !alarm {
                return Ok(output);
            }
            let storage = context.storage()?;
            let mut names = Vec::new();
            let catalog = SandboxCatalog::open(&context)?;
            for job in 0..2 {
                let Some(name) = storage.get_json(&super::actions::opening_key(job))? else {
                    continue;
                };
                let name: String = serde_json::from_value(name)?;
                assert!(catalog.get(&context, &name)?.is_none());
                names.push(name);
            }
            if !names.is_empty() {
                let state = catalog.parent(&context)?.map(|parent| parent.state);
                self.observed.try_send((names, state)).unwrap();
            }
            Ok(output)
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_enrollment_opens_both_granted_jobs_in_one_alarm_without_a_provider() {
    use super::repository::actions::permits::Active;
    use ed25519_dalek::SigningKey;

    let local = tempfile::tempdir().unwrap();
    let repository = Uuid::now_v7();
    let source = r#"on: workflow_dispatch
jobs:
  build:
    runs-on: ubuntu-latest
    strategy:
      matrix: {variant: [a, b]}
    steps: [{run: echo hi}]
"#;
    let plan = crate::actions::plan::fixture(source).unwrap();
    let mut options = crate::tests::actions::signed(
        local.path(),
        &SigningKey::from_bytes(&[11; 32]),
        &SigningKey::from_bytes(&[13; 32]),
        [serde_json::json!({
            "repository":repository,"owner_epoch":1,"commit":"a".repeat(40),"slots":2,
            "plan_digest":plan.digest().unwrap(),"image":format!("sha256:{}","5".repeat(64)),
            "fence_image":format!("sha256:{}","6".repeat(64)),"expires_ms":unix_now_ms().unwrap()+120000
        })],
    );
    options.slots = 2;
    let executor = Arc::new(enrollment::Enrollment::load(&options).await.unwrap());
    let (observed, mut witness) = tokio::sync::mpsc::channel(32);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node_with_application(
        local.path(),
        listener.local_addr().unwrap(),
        watch_opens(executor, observed),
    )
    .await;
    let client = &node.client;
    client.initialize(repository).await.unwrap();
    let row = submit(client, repository, source).await;
    assert_eq!(row.permitted, [0, 1].into());
    // With no provider both opens fail. The first alarm must leave both
    // intents durable even when one open returns an error first.
    let (opened, parent) = tokio::time::timeout(std::time::Duration::from_secs(20), witness.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(parent, None);
    assert_eq!(opened.len(), 2);
    let active = client
        .query::<Active>(repository, None, row.run)
        .await
        .unwrap()
        .output;
    assert_eq!(active.len(), 2);
    for permit in active {
        assert_eq!(
            opened[permit.assignment.job],
            permit.assignment.name().unwrap()
        );
    }
    stop(node.node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_of_two_repositories_use_the_sandbox_of_a_server_in_turn() {
    use super::repository::actions::{CancelRun, Entry, Lookup};
    use ed25519_dalek::SigningKey;
    use std::time::Duration;

    let local = tempfile::tempdir().unwrap();
    let repositories = [Uuid::now_v7(), Uuid::now_v7()];
    let source = r#"on: workflow_dispatch
jobs:
  build:
    runs-on: ubuntu-latest
    steps: [{run: echo hi}]
"#;
    let plan = crate::actions::plan::fixture(source).unwrap();
    let expires = unix_now_ms().unwrap() + 120_000;
    let options = crate::tests::actions::signed(
        local.path(),
        &SigningKey::from_bytes(&[11; 32]),
        &SigningKey::from_bytes(&[13; 32]),
        repositories.map(|repository| {
            serde_json::json!({
                "repository":repository,"owner_epoch":1,"commit":"a".repeat(40),
                "plan_digest":plan.digest().unwrap(),"image":format!("sha256:{}","5".repeat(64)),
                "fence_image":format!("sha256:{}","6".repeat(64)),"expires_ms":expires
            })
        }),
    );
    let executor = Arc::new(enrollment::Enrollment::load(&options).await.unwrap());
    let (observed, _witness) = tokio::sync::mpsc::channel(256);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node_with_application(
        local.path(),
        listener.local_addr().unwrap(),
        watch_opens(executor.clone(), observed),
    )
    .await;
    let client = &node.client;
    let until = async |run: &super::actions::Run, ready: fn(&Entry) -> bool| {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let row = client
                    .query::<Lookup>(run.key.repository, None, run.key.run)
                    .await
                    .unwrap()
                    .output
                    .unwrap();
                if ready(&row) {
                    return row;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap()
    };
    let claimed = |row: &Entry| !row.executing.is_empty();
    let [first, second] = repositories;
    client.initialize(first).await.unwrap();
    let running = submit(client, first, source).await.run;
    until(&running, claimed).await;
    // The second repository knows only its own jobs, so it grants one too.
    client.initialize(second).await.unwrap();
    let waiting = submit(client, second, source).await.run;
    let granted = until(&waiting, |row| row.grant_at.is_none()).await;
    assert_eq!(granted.permitted, [0].into());

    let cancel = CancelRun {
        attempt: 1,
        repository: first,
        owner_epoch: 1,
        run: running.key.run,
    };
    client
        .command::<CancelRun>(first, identity(), cancel)
        .await
        .unwrap();
    // The end of the first run wakes the second long before its own alarm.
    let next = until(&waiting, claimed).await;
    let ended = until(&running, |row| row.finished()).await;
    let time = |row: &Entry, field: &str| {
        let timing = serde_json::to_value(&row.timings[&0]).unwrap();
        timing[field].as_i64().unwrap()
    };
    assert!(time(&next, "started_ms") >= time(&ended, "finished_ms"));
    executor.closing.cancel();
    stop(node.node).await;
}

#[tokio::test]
async fn approvals_of_one_server_name_different_workflows_of_one_branch() {
    use crate::tests::actions::{approve, signed};
    use ed25519_dalek::SigningKey;

    let local = tempfile::tempdir().unwrap();
    let issuer = SigningKey::from_bytes(&[11; 32]);
    let expires = unix_now_ms().unwrap() + 120_000;
    let repository = Uuid::now_v7();
    let policy = |file: &str, digit: &str| {
        serde_json::json!({
            "repository":repository,"owner_epoch":1,"plan_digest":digit.repeat(64),
            "trusted_branch":{"reference":"refs/heads/main","on_push":true,
                "path":format!(".github/workflows/{file}.yml")},
            "image":format!("sha256:{}","5".repeat(64)),
            "fence_image":format!("sha256:{}","6".repeat(64)),"expires_ms":expires
        })
    };
    let policies = [policy("ci", "1"), policy("lint", "2")];
    let key = SigningKey::from_bytes(&[13; 32]);
    let options = signed(local.path(), &issuer, &key, policies);
    let host = enrollment::Enrollment::load(&options).await.unwrap();
    let workflows = &host.policies[&repository].workflows;
    let paths: Vec<_> = workflows.iter().map(|w| w.path.as_str()).collect();
    assert_eq!(
        paths,
        [".github/workflows/ci.yml", ".github/workflows/lint.yml"]
    );
    assert_ne!(workflows[0].enrollment, workflows[1].enrollment);

    // These could leave an event of the repository without a single answer.
    let second = &options.approvals[1];
    let original: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&second.policy).unwrap()).unwrap();
    for (pointer, value) in [
        ("/owner_epoch", serde_json::json!(2)),
        ("/trusted_branch/reference", "refs/heads/next".into()),
        ("/trusted_branch/path", ".github/workflows/ci.yml".into()),
    ] {
        let mut changed = original.clone();
        *changed.pointer_mut(pointer).unwrap() = value;
        approve(second, &issuer, &changed);
        let loaded = enrollment::Enrollment::load(&options).await;
        assert!(loaded.is_err(), "{pointer}");
    }
    // Another repository has its own owner and trusted branch.
    let other = Uuid::now_v7();
    let mut elsewhere = original.clone();
    elsewhere["repository"] = serde_json::json!(other);
    elsewhere["owner_epoch"] = 2.into();
    elsewhere["trusted_branch"]["reference"] = "refs/heads/next".into();
    elsewhere["trusted_branch"]["path"] = ".github/workflows/ci.yml".into();
    approve(second, &issuer, &elsewhere);
    let host = enrollment::Enrollment::load(&options).await.unwrap();
    let branch = |id| host.policies[&id].reference.as_str();
    assert_eq!(
        [branch(repository), branch(other)],
        ["refs/heads/main", "refs/heads/next"]
    );
    // Manual runs need a request, so they do not depend on the other approvals.
    let mut manual = original.clone();
    manual["trusted_branch"]["on_push"] = false.into();
    manual["trusted_branch"]["path"] = ".github/workflows/ci.yml".into();
    approve(second, &issuer, &manual);
    let host = enrollment::Enrollment::load(&options).await.unwrap();
    assert_eq!(host.policies[&repository].workflows.len(), 1);
}

#[tokio::test]
async fn an_operator_approves_one_runner_image_for_all_workflows() {
    use crate::tests::actions::{approve, signed};
    use ed25519_dalek::SigningKey;

    let local = tempfile::tempdir().unwrap();
    let issuer = SigningKey::from_bytes(&[11; 32]);
    let expires = unix_now_ms().unwrap() + 120_000;
    let repository = Uuid::now_v7();
    let policies = ["1", "2"].map(|digit| {
        serde_json::json!({
            "repository":repository,"owner_epoch":1,"commit":digit.repeat(40),
            "plan_digest":digit.repeat(64),"image":format!("sha256:{}","5".repeat(64)),
            "fence_image":format!("sha256:{}","6".repeat(64)),"expires_ms":expires
        })
    });
    let key = SigningKey::from_bytes(&[13; 32]);
    let options = signed(local.path(), &issuer, &key, policies);
    let mut loaded = Vec::new();
    // The release has image 5 and fence image 6.
    for images in [["5", "5"], ["7", "7"], ["7", "5"], ["6", "6"], ["x", "x"]] {
        for (files, digit) in options.approvals.iter().zip(images) {
            let document = std::fs::read(&files.policy).unwrap();
            let mut policy: serde_json::Value = serde_json::from_slice(&document).unwrap();
            policy["image"] = format!("sha256:{}", digit.repeat(64)).into();
            approve(files, &issuer, &policy);
        }
        loaded.push(enrollment::Enrollment::load(&options).await.is_ok());
    }
    assert_eq!(loaded, [true, true, false, false, false]);
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_enrollment_drives_only_the_approved_plan_after_grant() {
    use super::repository::actions::permits::{Active, Authority, Evidence};
    use super::repository::actions::{CancelResult, CancelRun, Lookup};
    use crate::tests::actions::{approve, public, signed};
    use cellar::sdk::containers::SandboxParentState;
    use ed25519_dalek::{Signer, SigningKey};
    use std::time::Duration;

    let repository = Uuid::now_v7();
    let source = r#"on: workflow_dispatch
jobs:
  build:
    runs-on: ubuntu-latest
    strategy:
      max-parallel: 1
      matrix: {variant: [a, b]}
    concurrency: {group: 'build-${{ matrix.variant }}', cancel-in-progress: true}
    steps: [{run: echo hi}]
"#;
    let plan = crate::actions::plan::fixture(source).unwrap();
    let local = tempfile::tempdir().unwrap();
    let issuer = SigningKey::from_bytes(&[11; 32]);
    let key = SigningKey::from_bytes(&[13; 32]);
    let expires = unix_now_ms().unwrap() + 120000;
    let options = signed(
        local.path(),
        &issuer,
        &key,
        [serde_json::json!({
            "repository":repository,"owner_epoch":1,"commit":"a".repeat(40),
            "plan_digest":plan.digest().unwrap(),"image":format!("sha256:{}","5".repeat(64)),
            "fence_image":format!("sha256:{}","6".repeat(64)),"expires_ms":expires
        })],
    );
    let files = &options.approvals[0];
    let document = std::fs::read(&files.policy).unwrap();
    std::fs::write(&files.signature, key.sign(&document).to_bytes()).unwrap();
    assert!(enrollment::Enrollment::load(&options).await.is_err());
    std::fs::write(&files.signature, issuer.sign(&document).to_bytes()).unwrap();
    let mut wrong = options.clone();
    wrong.release_key = public(&issuer);
    assert!(enrollment::Enrollment::load(&wrong).await.is_err());
    let mut wrong = options.clone();
    wrong.slots = 2;
    assert!(enrollment::Enrollment::load(&wrong).await.is_err());
    let mut wrong = options.clone();
    wrong.server_source = "0".repeat(40);
    assert!(enrollment::Enrollment::load(&wrong).await.is_err());
    let executor = Arc::new(enrollment::Enrollment::load(&options).await.unwrap());
    let (observed, mut witness) = tokio::sync::mpsc::channel(32);
    let application = watch_opens(executor.clone(), observed);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    // No container service means the open intent commits before Cellar
    // can reserve a child. The Linux probe exercises provider operations.
    let node = runtime::test_node_with_application(
        local.path(),
        listener.local_addr().unwrap(),
        application.clone(),
    )
    .await;
    let client = &node.client;
    client.initialize(repository).await.unwrap();
    let other = submit(client, repository, &source.replace("build-", "different-")).await;
    assert!(other.run.enrollment.is_none());
    // The approval can never start this run, so it must not take a slot.
    assert!(other.permitted.is_empty());
    let row = submit(client, repository, source).await;
    assert_eq!(row.permitted, [0].into());
    assert!(executor.authorizes(&row.run, unix_now_ms().unwrap()));
    assert!(!executor.authorizes(&row.run, expires));
    let mut moved = row.run.clone();
    moved.owner_epoch += 1;
    assert!(!executor.authorizes(&moved, unix_now_ms().unwrap()));
    let mut later = row.run.clone();
    later.commit = "b".repeat(40);
    assert!(executor.approve(&later, unix_now_ms().unwrap()).is_none());

    // Reusing a plan across commits requires a new, explicitly scoped signature.
    let mut policy: serde_json::Value = serde_json::from_slice(&document).unwrap();
    let load = async |document: &serde_json::Value| {
        approve(files, &issuer, document);
        enrollment::Enrollment::load(&options).await
    };
    // A log shows all output or only the approved lines, never both.
    policy["log_text"] = true.into();
    assert!(load(&policy).await.is_ok());
    policy["log_lines"] = serde_json::json!(["verified"]);
    assert!(load(&policy).await.is_err());
    for field in ["log_text", "log_lines"] {
        policy.as_object_mut().unwrap().remove(field);
    }
    let mirror = serde_json::json!({"host":"npm.example.com"});
    for (network, valid) in [
        (vec![mirror.clone(); 16], true),
        (vec![mirror.clone(); 17], false),
        (
            vec![mirror, serde_json::json!({"host":"github.com"})],
            false,
        ),
    ] {
        policy["network"] = network.into();
        assert_eq!(load(&policy).await.is_ok(), valid);
    }
    policy.as_object_mut().unwrap().remove("network");
    for slots in [0, 2, 3] {
        policy["slots"] = serde_json::json!(slots);
        assert!(load(&policy).await.is_err());
        let mut configured = options.clone();
        configured.slots = slots;
        assert_eq!(
            enrollment::Enrollment::load(&configured).await.is_ok(),
            slots == 2
        );
    }
    policy.as_object_mut().unwrap().remove("slots");
    policy["trusted_branch"] =
        serde_json::json!({"reference":row.run.reference,"path":row.run.path});
    assert!(load(&policy).await.is_err());
    policy.as_object_mut().unwrap().remove("commit");
    // An expired approval must not keep the server from starting.
    policy["expires_ms"] = 1.into();
    let expired = load(&policy).await.unwrap();
    assert!(expired.approve(&later, unix_now_ms().unwrap()).is_none());
    policy["expires_ms"] = expires.into();
    let branch = load(&policy).await.unwrap();
    let now = unix_now_ms().unwrap();
    assert!(!branch.authorizes(&row.run, now));
    later.enrollment = Some(branch.approve(&later, now).unwrap().0.to_owned());
    assert!(branch.authorizes(&later, now));
    assert!(!branch.authorizes(&later, expires));
    assert!(branch.approve(&moved, now).is_none());
    assert!(branch.approve(&other.run, now).is_none());
    later.reference.push_str("-fork");
    assert!(!branch.authorizes(&later, now));
    later.reference = row.run.reference.clone();
    later.path.push_str(".yml");
    assert!(!branch.authorizes(&later, now));
    policy["trusted_branch"]["include_updates"] = true.into();
    assert!(load(&policy).await.is_err());
    policy["trusted_branch"]["include_updates"] = false.into();
    policy["trusted_branch"]["on_pull_request"] = true.into();
    let pull = load(&policy).await.unwrap();
    assert!(pull.approve(&row.run, now).is_none());
    let updates = |host: enrollment::Enrollment| host.policies[&repository].updates();
    assert!(updates(pull).is_none());
    policy["trusted_branch"]["include_updates"] = true.into();
    assert!(updates(load(&policy).await.unwrap()).is_some());
    policy["trusted_branch"]["on_push"] = true.into();
    assert!(load(&policy).await.is_err());

    // A second event requires explicit opt-in and an independent plan.
    let push_digest = "7".repeat(64);
    for invalid in [row.run.plan_digest.clone(), "x".repeat(64), "a".repeat(63)] {
        policy["trusted_branch"]["push_plan_digest"] = invalid.into();
        assert!(load(&policy).await.is_err());
    }
    policy["trusted_branch"]["push_plan_digest"] = push_digest.clone().into();
    policy["trusted_branch"]["on_push"] = false.into();
    assert!(load(&policy).await.is_err());
    policy["trusted_branch"]["on_push"] = true.into();
    policy["trusted_branch"]["merge_group_plan_digest"] = push_digest.clone().into();
    assert!(load(&policy).await.is_err());
    policy["trusted_branch"]["merge_group_plan_digest"] = "8".repeat(64).into();
    let combined = load(&policy).await.unwrap();
    let events = &combined.policies[&repository].workflows[0];
    assert!(
        events.on_push && events.on_pull_request && events.include_updates && events.merge_group
    );
    let mut event = row.run.clone();
    assert!(combined.approve(&event, now).is_none());
    event.push = Some(super::repository::actions::push::Origin {
        plan: "e".repeat(64),
        previous: None,
        comparison: None,
    });
    assert!(combined.approve(&event, now).is_none());
    event.plan_digest = push_digest;
    event.enrollment = Some(combined.approve(&event, now).unwrap().0.to_owned());
    assert!(combined.authorizes(&event, now));
    event.pull = Some(super::repository::actions::pull::Origin {
        activity: super::repository::actions::pull::Activity::Opened,
        policy_revision: None,
        parents: None,
        transaction: None,
        number: 5,
        version: 1,
        base_ref: row.run.reference.clone(),
        base_oid: "c".repeat(40),
        head_ref: "refs/heads/topic".into(),
        head_oid: "b".repeat(40),
    });
    event.reference = "refs/pull/5/merge".into();
    event.plan_digest = row.run.plan_digest.clone();
    assert!(!combined.authorizes(&event, now));
    event.push = None;
    assert!(combined.authorizes(&event, now));
    for other_event in ["7", "8"] {
        event.plan_digest = other_event.repeat(64);
        assert!(!combined.authorizes(&event, now));
    }
    for (reference, path) in [
        ("refs/tags/main", ".github/workflows/ci.yml"),
        ("refs/heads/*", ".github/workflows/ci.yml"),
        ("refs/heads/main", ".github/workflows/nested/ci.yml"),
        ("refs/heads/main", ".github/workflows/ci.txt"),
    ] {
        policy["trusted_branch"] = serde_json::json!({"reference":reference,"path":path});
        assert!(load(&policy).await.is_err());
    }
    policy.as_object_mut().unwrap().remove("trusted_branch");
    assert!(load(&policy).await.is_err());
    let permit = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let mut active = client
                .query::<Active>(repository, None, row.run.clone())
                .await
                .unwrap()
                .output;
            if let Some(permit) = active.pop() {
                break permit;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(permit.evidence, Evidence::Open));
    assert_eq!(permit.assignment.executor, public(&key));
    let mut assignment = permit.assignment;
    let name = assignment.name().unwrap();
    let (_, lease) = client
        .query::<Authority>(repository, None, assignment.clone())
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(lease.sequence, 0);
    assert!(lease.until <= expires && lease.until > unix_now_ms().unwrap());
    assignment.executor = public(&issuer);
    assert!(matches!(
        client
            .query::<Authority>(repository, None, assignment)
            .await,
        Err(Error::RequestConflict)
    ));
    assert!(
        client
            .query::<Active>(repository, None, other.run.clone())
            .await
            .unwrap()
            .output
            .is_empty()
    );
    let opened = tokio::time::timeout(Duration::from_secs(20), witness.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(opened, (vec![name.clone()], None));
    // A server releases the Cells of its running jobs before it stops.
    executor.closing.cancel();
    stop(node.node).await;
    let restarted = runtime::test_node_with_application(
        local.path(),
        listener.local_addr().unwrap(),
        application,
    )
    .await;
    let client = &restarted.client;
    let run = row.run.key.run;
    let cancel = async |run| {
        assert!(matches!(
            client
                .command::<CancelRun>(
                    repository,
                    identity(),
                    CancelRun {
                        attempt: 1,
                        repository,
                        owner_epoch: 1,
                        run
                    }
                )
                .await
                .unwrap()
                .output,
            CancelResult::Accepted
        ));
    };
    cancel(other.run.key.run).await;
    // Displace only the open leg. Its sibling needs the same parent's
    // catalog and the sole enrolled slot after the interrupted open.
    let replacement = submit(client, repository, source).await;
    let sibling = tokio::time::timeout(Duration::from_secs(45), async {
        while let Some((names, state)) = witness.recv().await {
            if let Some(target) = names.into_iter().find(|target| target != &name) {
                assert_eq!(state, None);
                return target;
            }
        }
        panic!("missing sibling open");
    })
    .await
    .unwrap();
    let active = client
        .query::<Active>(repository, None, row.run.clone())
        .await
        .unwrap()
        .output;
    let [active] = active.as_slice() else {
        panic!("expected only the sibling claim");
    };
    assert_eq!(active.assignment.job, 1);
    assert_eq!(active.assignment.name().unwrap(), sibling);
    assert!(matches!(active.evidence, Evidence::Open));
    let view = client
        .query::<super::actions::Inspect>(Address::ActionRun(row.run.key), None, row.run.clone())
        .await
        .unwrap()
        .output;
    assert_eq!(view.jobs[0].superseded_by, Some(replacement.run.key.run));
    assert_eq!(view.permits, [1].into());
    let lookup = async |run| {
        client
            .query::<Lookup>(repository, None, run)
            .await
            .unwrap()
            .output
            .unwrap()
    };
    let queued = lookup(replacement.run.key.run).await;
    assert!(queued.behind(Some(0)).is_none() && queued.permitted.is_empty());
    cancel(run).await;
    tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let prior = lookup(run).await;
            if prior.finished() {
                assert_eq!(prior.phase(), "cancelled");
                assert!(prior.executing.is_empty());
                let next = lookup(replacement.run.key.run).await;
                assert_eq!(next.permitted, [0].into());
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some((names, state)) = witness.recv().await {
            if names.contains(&sibling) && state == Some(SandboxParentState::Deleted) {
                return;
            }
        }
        panic!("missing terminal sandbox catalog");
    })
    .await
    .unwrap();
    stop(restarted.node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_job_retry_grants_only_failed_work_and_preserves_successful_outputs() {
    use crate::actions::plan::{Change, Observation, Outcome};
    use crate::cells::actions::{Apply, Inspect, PrepareStep, RetainedPlan, Scope, Update};
    use crate::cells::repository::actions::{Binding, Decision, rerun::Rerun};
    use std::time::Duration;
    let local = tempfile::tempdir().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), public.local_addr().unwrap()).await;
    let client = &node.client;
    let repository = Uuid::now_v7();
    client.initialize(repository).await.unwrap();
    let entry = submit(
        client,
        repository,
        r#"on: workflow_dispatch
jobs:
  build:
    runs-on: ubuntu-latest
    outputs:
      version: ${{ github.run_attempt }}
    steps: [{run: echo build}]
  test:
    runs-on: ubuntu-latest
    steps: [{run: echo test}]
  deploy:
    needs: [build, test]
    runs-on: ubuntu-latest
    steps:
      - run: echo ${{ needs.build.outputs.version }}-${{ github.run_attempt }}
"#,
    )
    .await;
    let ready = async |run: &crate::cells::actions::Run, count: usize| {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Ok(view) = client
                    .query::<Inspect>(Address::ActionRun(run.key), None, run.clone())
                    .await
                    && view.output.permits.len() == count
                {
                    break view.output;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap()
    };
    let first = ready(&entry.run, 2).await;
    let results = first
        .permits
        .iter()
        .map(|&i| {
            let mut result = Outcome::default();
            if first.jobs[i].id == "test[0]" {
                result.failed = true;
            } else {
                result.outputs.insert("version".into(), "1".into());
            }
            (i, Change::Completed(result))
        })
        .collect();
    let target = Address::ActionRun(entry.run.key);
    client
        .command::<Apply>(
            target,
            identity(),
            Update {
                run: entry.run.clone(),
                scope: Scope::Jobs(results),
            },
        )
        .await
        .unwrap();
    let (plan, replay) = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(input) = client
                .query::<RetainedPlan>(
                    target,
                    None,
                    (entry.run.clone(), crate::cells::actions::RerunScope::Failed),
                )
                .await
                .unwrap()
                .output
            {
                break input;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let request = Rerun {
        binding: Binding {
            actor: directory::IdentityKey {
                issuer: "urn:crab:test".into(),
                subject: "alice".into(),
            },
            repository,
            owner_epoch: 1,
            submission: Uuid::now_v7(),
            fingerprint: "d".repeat(64),
        },
        previous: entry.run.key,
        plan,
        replay,
    };
    let Decision::Accepted(next) = client
        .command::<Rerun>(repository, identity(), request)
        .await
        .unwrap()
        .output
    else {
        panic!("failed rerun rejected")
    };
    let view = ready(&next, 1).await;
    assert_eq!(view.reused_jobs.get("build[0]"), Some(&1));
    let test = *view.permits.first().unwrap();
    assert_eq!(view.jobs[test].id, "test[0]");
    let target = Address::ActionRun(next.key);
    let demand = client
        .command::<Apply>(
            target,
            identity(),
            Update {
                run: (*next).clone(),
                scope: Scope::Jobs([(test, Change::Completed(Outcome::default()))].into()),
            },
        )
        .await
        .unwrap()
        .output;
    let deploy = *demand.ready.first().unwrap();
    assert_eq!(view.jobs[deploy].id, "deploy[0]");
    // Drive the ordinary grant directly after supplying a synthetic completion.
    client
        .command::<crate::cells::actions::Grant>(
            target,
            identity(),
            crate::cells::actions::Grant {
                run: (*next).clone(),
                jobs: demand.ready,
            },
        )
        .await
        .unwrap();
    let step = client
        .query::<PrepareStep>(
            target,
            None,
            PrepareStep {
                run: *next,
                job: deploy,
                step: 0,
                observation: Observation::default(),
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(step["run"], "echo 1-2");
    stop(node.node).await;
}
