use super::*;
use crate::{
    app,
    cells::{CellClient, runtime},
};
use cellule::sdk::ShutdownMode;

async fn write<M: Mutation>(cells: &CellClient, repository: Uuid, input: M::Input) -> M::Output {
    app::command_output(
        cells
            .command::<M>(repository, app::mutation_identity().unwrap(), input)
            .await,
    )
    .unwrap()
}

fn binding(repository: Uuid) -> Binding {
    Binding {
        id: Uuid::new_v4(),
        repository,
        reference: "refs/heads/main".into(),
        actor: IdentityKey {
            issuer: "https://issuer.test".into(),
            subject: "alice".into(),
        },
        digest: [1; 32],
        kind: Kind::Create,
        target: Target {
            ownership_epoch: 1,
            placement_generation: 1,
            prefix: "repositories/fixture".into(),
        },
    }
}

fn author(name: &str) -> Author {
    Author {
        name: name.into(),
        email: "alice@users.crab.invalid".into(),
    }
}

fn saved(outcome: Outcome) -> Record {
    let Outcome::Saved(record) = outcome else {
        panic!("expected frozen record")
    };
    *record
}

async fn close(node: runtime::RunningCells) {
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn exact_command_freezes_first_author_and_update_across_restart_and_fresh_transport_ids() {
    let directory = tempfile::tempdir().unwrap();
    let node = runtime::test_node(directory.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let repository = Uuid::new_v4();
    node.client.initialize(repository).await.unwrap();
    let binding = binding(repository);
    let (first, concurrent) = tokio::join!(
        write::<Reserve>(
            &node.client,
            repository,
            Reservation {
                binding: binding.clone(),
                author: author("First author")
            }
        ),
        write::<Reserve>(
            &node.client,
            repository,
            Reservation {
                binding: binding.clone(),
                author: author("First author")
            }
        ),
    );
    let first = saved(first);
    assert_eq!(first, saved(concurrent));
    let replay = saved(
        write::<Reserve>(
            &node.client,
            repository,
            Reservation {
                binding: binding.clone(),
                author: author("Later profile"),
            },
        )
        .await,
    );
    assert_eq!(first, replay);
    for changed in [
        Binding {
            digest: [2; 32],
            ..binding.clone()
        },
        Binding {
            actor: IdentityKey {
                issuer: binding.actor.issuer.clone(),
                subject: "bob".into(),
            },
            ..binding.clone()
        },
        Binding {
            kind: Kind::Upload,
            ..binding.clone()
        },
        Binding {
            target: Target {
                ownership_epoch: 2,
                ..binding.target.clone()
            },
            ..binding.clone()
        },
    ] {
        assert!(matches!(
            write::<Reserve>(
                &node.client,
                repository,
                Reservation {
                    binding: changed,
                    author: author("Changed")
                }
            )
            .await,
            Outcome::Conflict
        ));
    }
    assert!(
        node.client
            .command::<Reserve>(
                repository,
                app::mutation_identity().unwrap(),
                Reservation {
                    binding: Binding {
                        repository: Uuid::new_v4(),
                        ..binding.clone()
                    },
                    author: author("Wrong repository")
                }
            )
            .await
            .is_err()
    );
    let intended = Intended {
        reference: "refs/heads/main".into(),
        old: Some("1".repeat(40)),
        new: "2".repeat(40),
        plan_id: binding.plan().unwrap(),
    };
    let frozen = saved(
        write::<Freeze>(
            &node.client,
            repository,
            FreezeInput {
                binding: binding.clone(),
                intended: intended.clone(),
            },
        )
        .await,
    );
    assert_eq!(frozen.author, first.author);
    assert_eq!(frozen.seconds, first.seconds);
    let mut changed = intended;
    changed.new = "3".repeat(40);
    assert!(matches!(
        write::<Freeze>(
            &node.client,
            repository,
            FreezeInput {
                binding: binding.clone(),
                intended: changed
            }
        )
        .await,
        Outcome::Conflict
    ));
    close(node).await;
    let node = runtime::test_node(directory.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let recovered = saved(
        node.client
            .query::<Get>(repository, None, binding)
            .await
            .unwrap()
            .output,
    );
    assert_eq!(recovered, frozen);
    close(node).await;
}

pub(in crate::cells::repository) struct Unprepare;

impl Mutation for Unprepare {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 59021;
    type Input = ();
    type Output = ();

    fn execute(context: &mut Transaction<'_>, _: ()) -> crate::cells::Result<MutationResult<()>> {
        context.delete_document(STATE)?;
        Ok(MutationResult::Success(()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn explicit_preparation_and_file_metadata_work_during_discussion_rebuild() {
    use crate::cells::repository::search::index::{RebuildIndex, RebuildSearchInput};
    let directory = tempfile::tempdir().unwrap();
    let node = runtime::test_node(directory.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let repository = Uuid::new_v4();
    node.client.initialize(repository).await.unwrap();
    write::<Unprepare>(&node.client, repository, ()).await;
    let binding = binding(repository);
    assert!(matches!(
        write::<Reserve>(
            &node.client,
            repository,
            Reservation {
                binding: binding.clone(),
                author: author("Alice")
            }
        )
        .await,
        Outcome::PreparationRequired
    ));
    write::<RebuildIndex>(
        &node.client,
        repository,
        RebuildSearchInput::Begin {
            expected: Some(repository),
            generation: Uuid::new_v4(),
        },
    )
    .await;
    assert!(matches!(
        write::<Prepare>(
            &node.client,
            repository,
            PrepareLifecycleInput { version: 0 }
        )
        .await,
        PrepareLifecycleOutcome::Applied(LifecycleStatus::Ready)
    ));
    let record = saved(
        write::<Reserve>(
            &node.client,
            repository,
            Reservation {
                binding: binding.clone(),
                author: author("Alice"),
            },
        )
        .await,
    );
    let intended = Intended {
        reference: "refs/heads/main".into(),
        old: None,
        new: "1".repeat(40),
        plan_id: binding.plan().unwrap(),
    };
    assert!(matches!(
        write::<Freeze>(&node.client, repository, FreezeInput { binding, intended }).await,
        Outcome::Saved(_)
    ));
    let blocked = node
        .client
        .command::<CreateIssue>(
            repository,
            app::mutation_identity().unwrap(),
            CreateIssueInput {
                metadata: Default::default(),
                submission_id: *Uuid::new_v4().as_bytes(),
                author: RepositoryAuthor {
                    issuer: record.binding.actor.issuer,
                    subject: record.binding.actor.subject,
                    name: "Alice".into(),
                },
                title: "Blocked".into(),
                body: String::new(),
            },
        )
        .await;
    assert!(matches!(
        blocked,
        Err(crate::cells::Error::IndexUnavailable)
    ));
    close(node).await;
}

#[test]
fn maximum_qualified_identity_keeps_the_command_below_native_limits_without_content() {
    let mut binding = binding(Uuid::new_v4());
    binding.actor.issuer = "🦀".repeat(4096);
    binding.actor.subject = "🦀".repeat(1024);
    binding.target.prefix = "p".repeat(1024);
    binding.reference = format!("refs/heads/{}", "x".repeat(4085));
    let reservation = Reservation {
        binding: binding.clone(),
        author: Author {
            name: "🦀".repeat(160),
            email: "e".repeat(256),
        },
    };
    let record = Record {
        format: 1,
        binding: binding.clone(),
        author: reservation.author.clone(),
        seconds: i64::MAX as u64,
        intended: Some(Intended {
            reference: binding.reference.clone(),
            old: Some("1".repeat(40)),
            new: "2".repeat(40),
            plan_id: binding.plan().unwrap(),
        }),
        iceberg_artifact: None,
        replay_bucket: None,
        iceberg_rejection: None,
    };
    assert!(
        serde_json::to_vec(&record).unwrap().len() < crate::cells::application::MAX_DOCUMENT_BYTES
    );
    assert!(serde_json::to_vec(&reservation).unwrap().len() < 32 * 1024);
}

pub(in crate::cells::repository) struct ReclaimLater;

impl Mutation for ReclaimLater {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_495;
    type Input = iceberg_maintenance::Scope;
    type Output = ();

    fn execute(
        cx: &mut Transaction<'_>,
        scope: Self::Input,
    ) -> crate::cells::Result<MutationResult<()>> {
        let sweep = iceberg_replay::oldest(cx, scope)?.unwrap();
        assert!(matches!(
            iceberg_replay::Reclaim::execute(cx, (scope, sweep))?,
            MutationResult::Rejected(())
        ));
        assert_eq!(iceberg_replay::retired(cx, scope)?, 0);
        cx.wait(42 * 60 * 1000);
        let outcome = iceberg_replay::Reclaim::execute(cx, (scope, sweep))?;
        assert_eq!(iceberg_replay::retired(cx, scope)?, 1);
        assert!(matches!(
            iceberg_replay::Reclaim::execute(cx, (scope, sweep))?,
            MutationResult::Rejected(())
        ));
        assert_eq!(iceberg_replay::retired(cx, scope)?, 1);
        Ok(outcome)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_browser_ids_never_reserve_a_second_publication_after_reclamation() {
    let directory = tempfile::tempdir().unwrap();
    let node = runtime::test_node(directory.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let repository = Uuid::new_v4();
    node.client.initialize(repository).await.unwrap();
    let mut binding = binding(repository);
    binding.kind = Kind::Iceberg;
    let scope = iceberg_maintenance::Scope {
        ownership: 1,
        placement: 1,
    };
    let request = || {
        (
            Reservation {
                binding: binding.clone(),
                author: author("Alice"),
            },
            iceberg_replay::Source::Browser,
        )
    };
    for _ in 0..2 {
        let result = write::<iceberg_replay::Reserve>(&node.client, repository, request())
            .await
            .unwrap();
        assert!(saved(result).replay_bucket.is_some());
    }
    write::<ReclaimLater>(&node.client, repository, scope).await;
    assert!(
        write::<iceberg_replay::Reserve>(&node.client, repository, request())
            .await
            .is_none()
    );
    close(node).await;
}
