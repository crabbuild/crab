use super::*;
use crate::{
    app,
    cells::{Address, CellClient, directory::security_audit as sink, runtime},
};
use cellule::sdk::ShutdownMode;
use serde_json::json;

pub(crate) struct Seed;

impl Mutation for Seed {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 59020;
    type Input = serde_json::Value;
    type Output = ();

    fn execute(
        context: &mut Transaction<'_>,
        value: Self::Input,
    ) -> crate::cells::Result<MutationResult<()>> {
        context.put_document(KEY, &value)?;
        Ok(MutationResult::Success(()))
    }
}

fn create(version: u64, id: Uuid) -> Input {
    Input {
        expected_version: version,
        sign_in_id: Uuid::from_u128(7),
        edit: Edit::Create {
            proof: Proof {
                id,
                digest: [1; 32],
            },
            name: "😀".repeat(80),
            days: 30,
            creator: RepositoryAuthor {
                issuer: "https://issuer.test".into(),
                subject: "alice".into(),
                name: "😀".repeat(160),
            },
        },
    }
}

async fn write<M: Mutation>(
    cells: &CellClient,
    target: impl Into<Address>,
    input: M::Input,
) -> M::Output {
    app::command_output(
        cells
            .command::<M>(target, app::mutation_identity().unwrap(), input)
            .await,
    )
    .unwrap()
}

async fn pending(cells: &CellClient, repository: Uuid) -> Option<audit::Pending> {
    cells
        .query::<PendingAudit>(repository, None, ())
        .await
        .unwrap()
        .output
}

async fn close(node: runtime::RunningCells) {
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn all_grants_revoke_without_the_sink_and_exact_delivery_recovers_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let node = runtime::test_node(directory.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let repository = Uuid::new_v4();
    node.client.initialize(repository).await.unwrap();
    let mut ids = Vec::new();
    for version in 0..32 {
        let id = Uuid::new_v4();
        assert!(matches!(
            write::<Change>(&node.client, repository, create(version, id)).await,
            Outcome::Saved
        ));
        ids.push(id);
    }
    assert!(matches!(
        write::<Change>(&node.client, repository, create(32, Uuid::new_v4())).await,
        Outcome::AuditPending
    ));
    for (offset, id) in ids.iter().enumerate() {
        assert!(matches!(
            write::<Change>(
                &node.client,
                repository,
                Input {
                    expected_version: 32 + offset as u64,
                    sign_in_id: Uuid::from_u128(8),
                    edit: Edit::Revoke { id: *id }
                }
            )
            .await,
            Outcome::Saved
        ));
        assert!(
            node.client
                .query::<Verify>(
                    repository,
                    None,
                    Proof {
                        id: *id,
                        digest: [1; 32]
                    }
                )
                .await
                .unwrap()
                .output
                .is_none()
        );
    }
    assert_eq!(
        node.client
            .query::<GetAuditStatus>(repository, None, ())
            .await
            .unwrap()
            .output,
        AuditStatus::Ready { pending: 64 }
    );
    let before = pending(&node.client, repository).await.unwrap();
    assert!(matches!(
        write::<Change>(&node.client, repository, create(64, Uuid::new_v4())).await,
        Outcome::AuditPending
    ));
    close(node).await;
    let node = runtime::test_node(directory.path(), "127.0.0.1:8788".parse().unwrap()).await;
    assert_eq!(
        pending(&node.client, repository).await.unwrap().event,
        before.event
    );
    node.client.initialize(Address::Directory).await.unwrap();
    write::<sink::Prepare>(&node.client, Address::Directory, ()).await;
    for ordinal in 0..64 {
        let next = pending(&node.client, repository).await.unwrap();
        let append = || sink::AppendInput {
            event: next.event.clone(),
            digest: next.digest,
        };
        let ack = write::<sink::Append>(&node.client, Address::Directory, append()).await;
        let repeated = write::<sink::Append>(&node.client, Address::Directory, append()).await;
        assert_eq!(ack, repeated);
        if ordinal == 0 {
            let mut zero = ack.clone();
            zero.sequence = 0;
            assert!(
                node.client
                    .command::<Acknowledge>(repository, app::mutation_identity().unwrap(), zero)
                    .await
                    .is_err()
            );
        }
        let mut wrong = ack.clone();
        wrong.digest[0] ^= 1;
        assert!(
            node.client
                .command::<Acknowledge>(repository, app::mutation_identity().unwrap(), wrong)
                .await
                .is_err()
        );
        assert_eq!(
            pending(&node.client, repository).await.unwrap().digest,
            next.digest
        );
        assert!(write::<Acknowledge>(&node.client, repository, ack.clone()).await);
        assert!(!write::<Acknowledge>(&node.client, repository, ack).await);
    }
    assert!(pending(&node.client, repository).await.is_none());
    let snapshot = node
        .client
        .query::<List>(repository, None, ())
        .await
        .unwrap()
        .output;
    assert_eq!(snapshot.version, 64);
    assert!(snapshot.tokens.is_empty());
    assert!(matches!(
        write::<Change>(&node.client, repository, create(0, ids[0])).await,
        Outcome::Stale
    ));
    close(node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn explicit_preparation_preserves_legacy_grants_and_reserves_negative_revision_capacity() {
    let directory = tempfile::tempdir().unwrap();
    let node = runtime::test_node(directory.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let repository = Uuid::new_v4();
    node.client.initialize(repository).await.unwrap();
    let id = Uuid::new_v4();
    let token = json!({"summary":{"id":id,"name":"Legacy","created_at":1,"expires_at":u64::MAX,"creator_name":"Alice"},"digest":vec![1;32]});
    for (version, ready) in [(MAX_NUMBER - 1, true), (MAX_NUMBER, false)] {
        write::<Seed>(
            &node.client,
            repository,
            json!({"version":version,"tokens":[token.clone()]}),
        )
        .await;
        assert_eq!(
            node.client
                .query::<GetAuditStatus>(repository, None, ())
                .await
                .unwrap()
                .output,
            AuditStatus::Legacy
        );
        assert!(
            node.client
                .query::<Verify>(
                    repository,
                    None,
                    Proof {
                        id,
                        digest: [1; 32]
                    }
                )
                .await
                .is_err()
        );
        let prepare = node
            .client
            .command::<PrepareAudit>(repository, app::mutation_identity().unwrap(), ())
            .await;
        if ready {
            assert!(prepare.is_ok());
            assert!(pending(&node.client, repository).await.is_none());
            assert_eq!(
                node.client
                    .query::<Verify>(
                        repository,
                        None,
                        Proof {
                            id,
                            digest: [1; 32]
                        }
                    )
                    .await
                    .unwrap()
                    .output,
                Some(u64::MAX)
            );
            assert!(matches!(
                write::<Change>(
                    &node.client,
                    repository,
                    Input {
                        expected_version: version,
                        sign_in_id: Uuid::from_u128(9),
                        edit: Edit::Revoke { id }
                    }
                )
                .await,
                Outcome::Saved
            ));
            assert!(
                node.client
                    .command::<Change>(
                        repository,
                        app::mutation_identity().unwrap(),
                        create(MAX_NUMBER, Uuid::new_v4())
                    )
                    .await
                    .is_err()
            );
        } else {
            assert!(prepare.is_err());
            assert_eq!(
                node.client
                    .query::<GetAuditStatus>(repository, None, ())
                    .await
                    .unwrap()
                    .output,
                AuditStatus::Legacy
            );
        }
    }
    close(node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_maintenance_during_index_rebuild_keeps_discussion_writes_blocked() {
    use crate::cells::repository::{
        CreateIssue, CreateIssueInput,
        search::index::{
            GetSearchIndexStatus, RebuildIndex, RebuildSearchInput, RebuildSearchOutcome,
            SearchIndexStatus,
        },
    };
    let directory = tempfile::tempdir().unwrap();
    let node = runtime::test_node(directory.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let legacy = Uuid::new_v4();
    let queued = Uuid::new_v4();
    for repository in [legacy, queued] {
        node.client.initialize(repository).await.unwrap();
    }
    write::<Seed>(&node.client, legacy, json!({"version":0,"tokens":[]})).await;
    assert!(matches!(
        write::<Change>(&node.client, queued, create(0, Uuid::new_v4())).await,
        Outcome::Saved
    ));
    node.client.initialize(Address::Directory).await.unwrap();
    write::<sink::Prepare>(&node.client, Address::Directory, ()).await;
    let event = pending(&node.client, queued).await.unwrap();
    let ack = write::<sink::Append>(
        &node.client,
        Address::Directory,
        sink::AppendInput {
            event: event.event,
            digest: event.digest,
        },
    )
    .await;
    for repository in [legacy, queued] {
        assert!(matches!(
            write::<RebuildIndex>(
                &node.client,
                repository,
                RebuildSearchInput::Begin {
                    expected: Some(repository),
                    generation: Uuid::new_v4()
                }
            )
            .await,
            RebuildSearchOutcome::Progress {
                status: SearchIndexStatus::Building { .. }
            }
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
                        issuer: "https://issuer.test".into(),
                        subject: "alice".into(),
                        name: "Alice".into(),
                    },
                    title: "Blocked during rebuild".into(),
                    body: String::new(),
                },
            )
            .await;
        assert!(matches!(
            blocked,
            Err(crate::cells::Error::IndexUnavailable)
        ));
    }
    assert_eq!(
        write::<PrepareAudit>(&node.client, legacy, ()).await,
        AuditStatus::Ready { pending: 0 }
    );
    assert!(write::<Acknowledge>(&node.client, queued, ack).await);
    assert!(pending(&node.client, queued).await.is_none());
    for repository in [legacy, queued] {
        assert!(matches!(
            node.client
                .query::<GetSearchIndexStatus>(repository, None, ())
                .await
                .unwrap()
                .output,
            SearchIndexStatus::Building { .. }
        ));
    }
    close(node).await;
}
