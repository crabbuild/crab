use super::*;

const BRANCH: &str = "refs/heads/main";

fn author() -> RepositoryAuthor {
    RepositoryAuthor {
        issuer: "https://identity.test".into(),
        subject: "writer".into(),
        name: "Writer".into(),
    }
}

async fn seed_queue(
    cell: &crate::cells::RepositoryCell,
    actor: &RepositoryAuthor,
    count: u64,
) -> Vec<Uuid> {
    let base_oid = "a".repeat(40);
    let head_oid = "b".repeat(40);
    for pull in 1..=count {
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
                    author: actor.clone(),
                    title: "Queued change".into(),
                    body: String::new(),
                    base_ref: BRANCH.into(),
                    base_oid: base_oid.clone(),
                    head_ref: format!("refs/heads/feature-{pull}"),
                    head_repository: None,
                    head_oid: head_oid.clone(),
                },
            )
            .await
            .unwrap();
        assert!(matches!(opened.output, CreatePullOutcome::Created(_)));
    }
    let mut ids = Vec::new();
    for pull in (1..=count).rev() {
        let id = Uuid::now_v7();
        ids.push(id);
        let result = cell
            .client
            .command::<Edit>(
                &cell.target,
                crate::app::mutation_identity().unwrap(),
                Change::Arm {
                    version: 1,
                    job: Box::new(Job {
                        pull,
                        id,
                        actor: actor.clone(),
                        base_ref: BRANCH.into(),
                        head_ref: format!("refs/heads/feature-{pull}"),
                        head_repository: None,
                        head_oid: head_oid.clone(),
                        tracked_head: None,
                        initial_base_oid: base_oid.clone(),
                        initial_version: 1,
                        generation: 0,
                        queue_method_revision: 0,
                        comparison_revision: None,
                        method: MergeMethod::MergeCommit,
                        message: String::new(),
                        when_ready: false,
                        queue: None,
                    }),
                    queue: true,
                    configured_queue_required: true,
                    ruleset_queue_required: false,
                },
            )
            .await
            .unwrap();
        assert!(matches!(result.output, Outcome::Saved));
    }
    ids
}

#[tokio::test(flavor = "multi_thread")]
async fn branch_queue_pages_follow_admission_order_across_removals() {
    let server = crate::tests::server::fixture().await;
    let repo = &server.repositories.values()[0];
    let cell = server.cells().unwrap().repository(repo.id).unwrap();
    let actor = author();
    let branch = BRANCH;
    let ids = seed_queue(&cell, &actor, LIMIT as u64 + 1).await;
    let read = async |branch: &str, before| {
        cell.client
            .query::<List>(
                &cell.target,
                None,
                Query {
                    branch: branch.into(),
                    before,
                    actor: actor.clone(),
                    can_write: false,
                    can_admin: false,
                },
            )
            .await
    };
    let first = read(branch, None).await.unwrap().output;
    assert_eq!(
        first
            .items
            .iter()
            .map(|entry| entry.pull)
            .collect::<Vec<_>>(),
        (2..=LIMIT as u64 + 1).rev().collect::<Vec<_>>()
    );
    assert!(matches!(first.items[0].state, EntryState::Preparing));
    assert!(matches!(first.items[1].state, EntryState::Waiting));
    assert!(first.items.iter().all(|entry| entry.can_remove));

    assert!(
        read("refs/heads/another", first.next.clone())
            .await
            .is_err()
    );
    let result = cell
        .client
        .command::<Edit>(
            &cell.target,
            crate::app::mutation_identity().unwrap(),
            Change::Disarm {
                pull: 2,
                id: ids[LIMIT - 1],
                reason: Stop::Canceled,
                front_revision: None,
            },
        )
        .await
        .unwrap();
    assert!(matches!(result.output, Outcome::Saved));
    let last = read(branch, first.next).await.unwrap().output;
    assert_eq!(
        last.items
            .iter()
            .map(|entry| entry.pull)
            .collect::<Vec<_>>(),
        [1]
    );
    assert!(last.next.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_build_window_reaches_one_hundred_entries() {
    use crate::cells::repository::{
        ReplaceMergeMethods, ReplaceMergeMethodsInput, ReplaceMergeMethodsOutcome,
    };

    let server = crate::tests::server::fixture().await;
    let repo = &server.repositories.values()[0];
    let cell = server.cells().unwrap().repository(repo.id).unwrap();
    let actor = author();
    let configured = cell
        .client
        .command::<ReplaceMergeMethods>(
            &cell.target,
            crate::app::mutation_identity().unwrap(),
            ReplaceMergeMethodsInput {
                expected_version: 0,
                enabled: MergeMethod::ALL.to_vec(),
                auto_merge: None,
                delete_head_branches: None,
                merge_queue: None,
                merge_queue_method: None,
                merge_queue_builds: Some(100),
                merge_queue_timeout_minutes: None,
                merge_queue_branches: None,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        configured.output,
        ReplaceMergeMethodsOutcome::Saved(_)
    ));

    let ids = seed_queue(&cell, &actor, 101).await;
    let get = async |pull| {
        cell.client
            .query::<Get>(&cell.target, None, pull)
            .await
            .unwrap()
            .output
            .unwrap()
    };
    let bounded = get(2).await;
    assert_eq!(
        bounded
            .ahead
            .unwrap()
            .into_iter()
            .map(|prior| prior.pull)
            .collect::<Vec<_>>(),
        (3..=101).rev().collect::<Vec<_>>(),
    );
    assert!(get(1).await.ahead.is_none());
    let test = async |pull: u64| {
        cell.client
            .command::<Edit>(
                &cell.target,
                crate::app::mutation_identity().unwrap(),
                Change::Test {
                    pull,
                    id: ids[(101 - pull) as usize],
                    attempt: QueueTest {
                        request_id: Uuid::now_v7(),
                        version: 1,
                        base_oid: "a".repeat(40),
                        previous_oid: None,
                        order_revision: 0,
                    },
                    configured_queue_required: true,
                    ruleset_queue_required: false,
                },
            )
            .await
            .unwrap()
            .output
    };
    assert!(matches!(test(2).await, Outcome::Saved));
    assert!(matches!(test(1).await, Outcome::Disabled));
}

#[tokio::test(flavor = "multi_thread")]
async fn priority_and_begin_publication_fence_each_other() {
    let server = crate::tests::server::fixture().await;
    let repo = &server.repositories.values()[0];
    let cell = server.cells().unwrap().repository(repo.id).unwrap();
    let actor = author();
    let ids = seed_queue(&cell, &actor, 2).await;
    let job = cell
        .client
        .query::<Get>(&cell.target, None, 2)
        .await
        .unwrap()
        .output
        .unwrap()
        .job;
    let commit_oid = "c".repeat(40);
    let merge = PullMerge {
        request_id: job
            .publication_id(1, &job.initial_base_oid, Some(&commit_oid), 0)
            .into_bytes(),
        author: actor.clone(),
        method: job.method,
        pull_version: 1,
        base_oid: job.initial_base_oid.clone(),
        head_oid: job.head_oid.clone(),
        commit_oid,
        message: String::new(),
        created_at_ms: 1,
        publication_plan: Some("d".repeat(64)),
        bypass_rulesets: Vec::new(),
        tested_candidate: true,
    };
    let transition = async |transition, merge: &PullMerge| {
        cell.client
            .command::<super::super::super::merge::TransitionPullMerge>(
                &cell.target,
                crate::app::mutation_identity().unwrap(),
                TransitionPullMergeInput {
                    pull: 2,
                    merge: merge.clone(),
                    transition,
                },
            )
            .await
            .unwrap()
            .output
    };
    let edit = async |change| {
        cell.client
            .command::<Edit>(
                &cell.target,
                crate::app::mutation_identity().unwrap(),
                change,
            )
            .await
            .unwrap()
            .output
    };
    let prioritize = |pull: u64, request_id| {
        Change::Prioritize(Priority {
            pull,
            id: ids[(2 - pull) as usize],
            request_id,
            actor: actor.clone(),
            configured_queue_required: true,
            ruleset_queue_required: false,
        })
    };

    assert!(matches!(
        transition(PullMergeTransition::Begin, &merge).await,
        TransitionPullMergeOutcome::Applied(_)
    ));
    let request = Uuid::now_v7();
    assert!(matches!(
        edit(prioritize(1, request)).await,
        Outcome::MergePending
    ));
    let TransitionPullMergeOutcome::Applied(aborted) =
        transition(PullMergeTransition::Abort, &merge).await
    else {
        panic!("Expected the reserved publication to abort");
    };
    let stale = PullMerge {
        pull_version: aborted.version,
        request_id: job
            .publication_id(aborted.version, &merge.base_oid, Some(&merge.commit_oid), 0)
            .into_bytes(),
        ..merge
    };

    assert!(matches!(edit(prioritize(1, request)).await, Outcome::Saved));
    assert!(matches!(
        edit(prioritize(2, Uuid::now_v7())).await,
        Outcome::Saved
    ));
    // Even with the same pull back at the front, a worker holding the
    // original order cannot begin a merge or apply a failed-check decision.
    assert!(matches!(
        transition(PullMergeTransition::Begin, &stale).await,
        TransitionPullMergeOutcome::Conflict
    ));
    assert!(matches!(
        edit(Change::Disarm {
            pull: 2,
            id: ids[0],
            reason: Stop::ChecksFailed,
            front_revision: Some(0),
        })
        .await,
        Outcome::Changed
    ));
}
