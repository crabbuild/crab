use cellule::sdk::ShutdownMode;

use super::*;
use crate::{app, cells::runtime};

pub(in crate::cells::repository) struct ExpireLease;

impl Mutation for ExpireLease {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 59022;
    type Input = Target;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, target: Target) -> Result<MutationResult<()>> {
        let key = target.key()?;
        let mut job = context.document::<Job>(&key)?.unwrap();
        assert!(matches!(job.state, State::Leased(_)));
        job.save(context, &key, State::Leased(context.now_ms()))?;
        Ok(MutationResult::Success(()))
    }
}

/// Rewrites a Ready job's converted Parquet to the shape recorded before `sha256`.
pub(in crate::cells::repository) struct RetireReceipt;

impl Mutation for RetireReceipt {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 59023;
    type Input = Target;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, target: Target) -> Result<MutationResult<()>> {
        let key = target.key()?;
        let mut job = context.document::<serde_json::Value>(&key)?.unwrap();
        let parquet = &mut job["state"]["Complete"]["parquet"];
        *parquet = parquet["artifact"].take();
        context.put_document(&key, &job)?;
        Ok(MutationResult::Success(()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn receipt_without_converted_sha256_reads_as_absent_and_is_prepared_again() {
    let local = tempfile::tempdir().unwrap();
    let node = runtime::test_node(local.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let repository = Uuid::now_v7();
    node.client.initialize(repository).await.unwrap();
    let target = Target {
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
    };
    let id = || app::mutation_identity().unwrap();
    let admit = || {
        node.client
            .command::<Admit>(repository, id(), target.clone())
    };
    let get = || node.client.query::<Get>(repository, None, target.clone());
    assert!(admit().await.unwrap().output);
    let request = ClaimRequest {
        target: target.clone(),
        ticket: None,
    };
    let claimed = node.client.command::<Claim>(repository, id(), request);
    let attempt = claimed.await.unwrap().output.unwrap().attempt;
    let artifact = |tag| Artifact {
        digest: [tag; 32],
        bytes: 100,
    };
    let receipt = Receipt::Ready {
        native: Vec::new(),
        rows: 1,
        index: artifact(1),
        profile: artifact(2),
        parquet: Some(Converted {
            artifact: artifact(3),
            sha256: [4; 32],
        }),
    };
    let update = LeaseUpdate {
        target: target.clone(),
        attempt,
        update: Update::Publish(receipt),
    };
    node.client
        .command::<Advance>(repository, id(), update)
        .await
        .unwrap();
    assert!(matches!(
        get().await.unwrap().output,
        Some(Status::Complete(_))
    ));
    node.client
        .command::<RetireReceipt>(repository, id(), target.clone())
        .await
        .unwrap();
    assert!(get().await.unwrap().output.is_none());
    assert!(admit().await.unwrap().output);
    assert!(matches!(
        get().await.unwrap().output,
        Some(Status::Job(DatasetJob {
            state: DatasetJobState::Queued,
            ..
        }))
    ));
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
}

#[test]
fn stored_receipt_without_converted_sha256_decodes_as_absent() {
    let artifact = serde_json::json!({"digest": ([3u8; 32]), "bytes": 100});
    let receipt = |parquet, native| {
        serde_json::json!({
            "state": "ready", "rows": 1, "index": artifact, "profile": artifact,
            "parquet": parquet, "native": native,
        })
    };
    let native = serde_json::json!([{"bytes": 100, "sha256": ([5u8; 32])}]);
    let converted = serde_json::json!({"artifact": artifact, "sha256": ([4u8; 32])});
    let decoded = [
        receipt(artifact.clone(), serde_json::json!([])),
        receipt(serde_json::Value::Null, native),
        receipt(converted, serde_json::json!([])),
    ]
    .map(|value| Receipt::decode(value).unwrap().is_some());
    assert_eq!(decoded, [false, true, true]);
}

#[test]
fn native_receipts_before_file_identities_require_preparation() {
    let artifact = serde_json::json!({"digest": ([3u8; 32]), "bytes": 100});
    for value in [
        serde_json::json!({"state": "ready", "rows": 1, "index": artifact, "profile": artifact, "parquet": null}),
        serde_json::json!({"state": "columnar", "rows": 1, "root": artifact}),
    ] {
        assert!(Receipt::decode(value).unwrap().is_none());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn preparation_claim_survives_restart_and_fences_the_expired_worker() {
    let local = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let node = runtime::test_node(local.path(), address).await;
    let repository = Uuid::now_v7();
    node.client.initialize(repository).await.unwrap();
    let target = Target {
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
    };
    assert!(
        node.client
            .command::<Admit>(
                repository,
                app::mutation_identity().unwrap(),
                target.clone()
            )
            .await
            .unwrap()
            .output
    );
    let claim = || {
        node.client.command::<Claim>(
            repository,
            app::mutation_identity().unwrap(),
            ClaimRequest {
                target: target.clone(),
                ticket: None,
            },
        )
    };
    let (first, second) = tokio::join!(claim(), claim());
    let held = [first.unwrap().output, second.unwrap().output];
    assert_eq!(
        held.into_iter()
            .flatten()
            .map(|claim| claim.attempt)
            .collect::<Vec<_>>(),
        [1]
    );
    let page = |tag, end| CheckpointPage {
        artifact: Artifact {
            digest: [tag; 32],
            bytes: 100,
        },
        shards: 1,
        end,
    };
    let record = |ordinal, page| Update::Checkpoint {
        total_shards: 2,
        ordinal,
        page,
    };
    let advance = |update| {
        node.client.command::<Advance>(
            repository,
            app::mutation_identity().unwrap(),
            LeaseUpdate {
                target: target.clone(),
                attempt: 1,
                update,
            },
        )
    };
    let owner = Uuid::now_v7();
    let other = Uuid::now_v7();
    let offer = |ordinal| Update::Offer {
        ordinal,
        batches: vec![vec!["part.parquet".into()]],
    };
    let take = |ordinal, worker| Update::Take {
        ordinal,
        worker,
        slot: 0,
    };
    let finish = |ordinal, worker| Update::Finish {
        ordinal,
        worker,
        artifacts: vec![page(9, 50).artifact],
    };
    let batches = vec![vec!["a.parquet".into()], vec!["b.parquet".into()]];
    assert!(
        advance(Update::Offer {
            ordinal: 0,
            batches
        })
        .await
        .unwrap()
        .output
    );
    assert!(!advance(take(1, owner)).await.unwrap().output);
    assert!(advance(take(0, owner)).await.unwrap().output);
    assert!(!advance(take(0, other)).await.unwrap().output);
    let last = |worker| Update::Take {
        ordinal: 0,
        worker,
        slot: 1,
    };
    assert!(!advance(last(owner)).await.unwrap().output);
    let third = Uuid::now_v7();
    let (left, right) = tokio::join!(advance(last(other)), advance(last(third)));
    let won = left.unwrap().output;
    assert_ne!(won, right.unwrap().output);
    let (winner, loser) = if won { (other, third) } else { (third, other) };
    assert!(!advance(finish(0, loser)).await.unwrap().output);
    assert!(advance(finish(0, winner)).await.unwrap().output);
    assert!(
        !advance(Update::Withdraw { ordinal: 0 })
            .await
            .unwrap()
            .output
    );
    assert!(advance(record(0, page(1, 50))).await.is_err());
    assert!(!advance(finish(0, other)).await.unwrap().output);
    assert!(advance(finish(0, owner)).await.unwrap().output);
    assert!(!advance(finish(0, owner)).await.unwrap().output);
    assert!(advance(record(1, page(2, 50))).await.is_err());
    assert!(advance(record(0, page(1, 50))).await.unwrap().output);
    assert!(advance(record(0, page(1, 50))).await.unwrap().output);
    assert!(advance(record(0, page(2, 50))).await.is_err());
    assert!(advance(offer(1)).await.unwrap().output);
    assert!(!advance(finish(0, owner)).await.unwrap().output);
    assert!(advance(take(1, other)).await.unwrap().output);
    node.client
        .command::<ExpireLease>(
            repository,
            app::mutation_identity().unwrap(),
            target.clone(),
        )
        .await
        .unwrap();
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();

    let restarted = runtime::test_node(local.path(), address).await;
    let queued = restarted
        .client
        .query::<Due>(repository, None, target.scope)
        .await
        .unwrap();
    let work = queued.output.unwrap();
    assert!(work.offer.is_none());
    let recovered = work.target;
    assert_eq!(target.key().unwrap(), recovered.key().unwrap());
    let next = restarted
        .client
        .command::<Claim>(
            repository,
            app::mutation_identity().unwrap(),
            ClaimRequest {
                target: recovered,
                ticket: None,
            },
        )
        .await
        .unwrap();
    let next = next.output.unwrap();
    let mut progress = Progress::new(2).unwrap();
    progress.append(&page(1, 50)).unwrap();
    assert_eq!(next.attempt, 2);
    assert!(
        !restarted
            .client
            .command::<Advance>(
                repository,
                app::mutation_identity().unwrap(),
                LeaseUpdate {
                    target: target.clone(),
                    attempt: 1,
                    update: finish(1, other)
                }
            )
            .await
            .unwrap()
            .output
    );
    assert_eq!(next.progress, Some(progress));
    let checkpoints = |attempt, start| {
        restarted.client.query::<Checkpoints>(
            repository,
            None,
            CheckpointQuery {
                target: target.clone(),
                attempt,
                start,
            },
        )
    };
    assert!(checkpoints(1, 0).await.unwrap().output.is_none());
    assert_eq!(
        checkpoints(2, 0).await.unwrap().output.unwrap(),
        [page(1, 50)]
    );
    assert!(checkpoints(2, 1).await.unwrap().output.unwrap().is_empty());

    let advance = |attempt, update| {
        restarted.client.command::<Advance>(
            repository,
            app::mutation_identity().unwrap(),
            LeaseUpdate {
                target: target.clone(),
                attempt,
                update,
            },
        )
    };
    let publish = |progress| Update::PublishSharded {
        progress,
        root: Artifact {
            digest: [3; 32],
            bytes: 100,
        },
        equality: None,
    };
    assert!(!advance(1, record(1, page(9, 75))).await.unwrap().output);
    assert!(advance(2, publish(progress)).await.is_err());
    assert!(advance(2, record(1, page(2, 100))).await.unwrap().output);
    let mut wrong = progress;
    wrong.append(&page(9, 100)).unwrap();
    assert!(advance(2, publish(wrong)).await.is_err());
    progress.append(&page(2, 100)).unwrap();
    assert!(!advance(1, publish(progress)).await.unwrap().output);
    assert!(advance(2, publish(progress)).await.unwrap().output);
    let ready = restarted
        .client
        .query::<Get>(repository, None, target)
        .await
        .unwrap();
    assert!(matches!(
        ready.output,
        Some(Status::Complete(Receipt::Sharded { rows: 100, .. }))
    ));
    runtime::finish_shutdown(
        restarted
            .node
            .shutdown(ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn handoff_requires_new_progress_and_fences_previous_attempts() {
    let local = tempfile::tempdir().unwrap();
    let node = runtime::test_node(local.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let repository = Uuid::now_v7();
    node.client.initialize(repository).await.unwrap();
    let target = Target {
        scope: Scope {
            repository,
            ownership_epoch: 1,
            placement_generation: 1,
        },
        split: Split {
            search: None,
            commit: "b".repeat(40),
            config: "default".into(),
            split: "train".into(),
        },
    };
    node.client
        .command::<Admit>(
            repository,
            app::mutation_identity().unwrap(),
            target.clone(),
        )
        .await
        .unwrap();
    let advance = |attempt, update| {
        node.client.command::<Advance>(
            repository,
            app::mutation_identity().unwrap(),
            LeaseUpdate {
                target: target.clone(),
                attempt,
                update,
            },
        )
    };
    let mut progress = Progress::new(MAX_ATTEMPTS + 1).unwrap();
    for attempt in 1..=progress.total_shards {
        let claim = node
            .client
            .command::<Claim>(
                repository,
                app::mutation_identity().unwrap(),
                ClaimRequest {
                    target: target.clone(),
                    ticket: None,
                },
            )
            .await
            .unwrap()
            .output
            .unwrap();
        assert_eq!(claim.attempt, attempt);
        if attempt > 1 {
            assert_eq!(claim.progress, Some(progress));
            assert!(!advance(attempt - 1, Update::Renew).await.unwrap().output);
            assert!(advance(attempt, Update::Yield(progress)).await.is_err());
        }
        let page = CheckpointPage {
            artifact: Artifact {
                digest: [attempt as u8; 32],
                bytes: 47,
            },
            shards: 1,
            end: u64::from(attempt),
        };
        let ordinal = progress.pages;
        progress.append(&page).unwrap();
        assert!(
            advance(
                attempt,
                Update::Checkpoint {
                    total_shards: progress.total_shards,
                    ordinal,
                    page
                }
            )
            .await
            .unwrap()
            .output
        );
        if attempt < progress.total_shards {
            assert!(
                advance(attempt, Update::Yield(progress))
                    .await
                    .unwrap()
                    .output
            );
        } else {
            assert!(advance(attempt, Update::Yield(progress)).await.is_err());
            assert!(
                advance(
                    attempt,
                    Update::PublishSharded {
                        progress,
                        root: Artifact {
                            digest: [8; 32],
                            bytes: 100
                        },
                        equality: None
                    }
                )
                .await
                .unwrap()
                .output
            );
        }
    }
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn search_publication_requires_complete_coverage_and_a_live_lease() {
    let local = tempfile::tempdir().unwrap();
    let node = runtime::test_node(local.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let repository = Uuid::now_v7();
    node.client.initialize(repository).await.unwrap();
    let scope = Scope {
        repository,
        ownership_epoch: 1,
        placement_generation: 1,
    };
    let source = Target {
        scope,
        split: Split {
            commit: "a".repeat(40),
            config: "default".into(),
            split: "train".into(),
            search: None,
        },
    };
    let mut target = source.clone();
    target.split.search = Some(SearchSpec {
        field: "embedding".into(),
        dimension: 2,
        metric: "cosine".into(),
        model: "survey".into(),
        revision: "1".into(),
        columns: vec![],
    });
    assert_ne!(source.key().unwrap(), target.key().unwrap());
    let writer = SearchWriter {
        local: false,
        actor: crate::auth::Identity {
            issuer: "issuer".into(),
            subject: "writer".into(),
            name: "Writer".into(),
        },
    };
    let command = JobCommand {
        scope,
        actor: [4; 32],
        request: Uuid::now_v7(),
        action: JobAction::PrepareSearch(target.split.clone(), writer),
    };
    let result = node
        .client
        .command::<Control>(repository, app::mutation_identity().unwrap(), command)
        .await
        .unwrap();
    let JobOutcome::Applied(job) = result.output else {
        panic!("missing job")
    };
    let claim = || {
        node.client.command::<Claim>(
            repository,
            app::mutation_identity().unwrap(),
            ClaimRequest {
                target: target.clone(),
                ticket: None,
            },
        )
    };
    let advance = |attempt, update| {
        node.client.command::<Advance>(
            repository,
            app::mutation_identity().unwrap(),
            LeaseUpdate {
                target: target.clone(),
                attempt,
                update,
            },
        )
    };
    let first = claim().await.unwrap().output.unwrap();
    let page = CheckpointPage {
        artifact: Artifact {
            digest: [2; 32],
            bytes: 10,
        },
        shards: 1,
        end: 2,
    };
    let mut progress = Progress::new(2).unwrap();
    let checkpoint = |ordinal, page| Update::Checkpoint {
        total_shards: 2,
        ordinal,
        page,
    };
    assert!(
        advance(first.attempt, checkpoint(0, page.clone()))
            .await
            .unwrap()
            .output
    );
    progress.append(&page).unwrap();
    let publish = |progress| Update::PublishSearch {
        progress,
        root: Artifact {
            digest: [5; 32],
            bytes: 100,
        },
    };
    assert!(advance(first.attempt, publish(progress)).await.is_err());
    node.client
        .command::<ExpireLease>(
            repository,
            app::mutation_identity().unwrap(),
            target.clone(),
        )
        .await
        .unwrap();
    let second = claim().await.unwrap().output.unwrap();
    assert_eq!(second.progress, Some(progress));
    assert_eq!(second.writer.unwrap().actor.subject, "writer");
    let page = CheckpointPage { end: 5, ..page };
    assert!(
        advance(second.attempt, checkpoint(1, page.clone()))
            .await
            .unwrap()
            .output
    );
    progress.append(&page).unwrap();
    assert!(
        !advance(first.attempt, publish(progress))
            .await
            .unwrap()
            .output
    );
    assert!(
        advance(second.attempt, publish(progress))
            .await
            .unwrap()
            .output
    );
    assert!(
        !advance(second.attempt, publish(progress))
            .await
            .unwrap()
            .output
    );
    let binding = node
        .client
        .query::<GetSearch>(repository, None, (source.clone(), None))
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!((binding.id, binding.rows), (job.id, 5));
    assert!(
        node.client
            .query::<Get>(repository, None, source)
            .await
            .unwrap()
            .output
            .is_none()
    );
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
}
