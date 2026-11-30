use super::*;
use crate::cells::{CellClient, runtime};
use cellar::sdk::{NodeOutcome, ShutdownMode};
use uuid::Uuid;

async fn change(
    client: &CellClient,
    repository: Uuid,
    actor: AccountAuthority,
    starred: bool,
    version: u64,
) -> Option<Summary> {
    client
        .command::<Set>(
            repository,
            crate::app::mutation_identity().unwrap(),
            Change {
                actor,
                desired: Preference { starred, version },
            },
        )
        .await
        .unwrap()
        .output
}
async fn read(client: &CellClient, repository: Uuid, actor: Option<AccountAuthority>) -> Summary {
    client
        .query::<Get>(repository, None, actor)
        .await
        .unwrap()
        .output
}

#[tokio::test(flavor = "multi_thread")]
async fn canonical_star_owners_and_revision_tombstones_survive_native_restart() {
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let repository = Uuid::now_v7();
    let started = runtime::test_node(directory.path(), address).await;
    started.client.initialize(repository).await.unwrap();
    let first = AccountAuthority::Account {
        account: Uuid::from_u128(1),
    };
    let second = AccountAuthority::Account {
        account: Uuid::from_u128(2),
    };
    for (index, actor) in [first, second, AccountAuthority::Local]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            change(&started.client, repository, actor, true, 0).await,
            Some(Summary {
                count: index as u64 + 1,
                starred: true,
                version: 1
            })
        );
    }
    assert_eq!(
        change(&started.client, repository, first, true, 0).await,
        Some(Summary {
            count: 3,
            starred: true,
            version: 1
        })
    );
    assert_eq!(
        change(&started.client, repository, first, false, 1).await,
        Some(Summary {
            count: 2,
            starred: false,
            version: 2
        })
    );
    assert_eq!(
        change(&started.client, repository, first, true, 1).await,
        None
    );
    assert!(
        started
            .client
            .query::<Get>(
                repository,
                None,
                Some(AccountAuthority::Account {
                    account: Uuid::nil()
                })
            )
            .await
            .is_err()
    );
    let NodeOutcome::Stopped(report) = started.node.shutdown(ShutdownMode::Preserve).await.unwrap()
    else {
        panic!("native star node did not stop")
    };
    assert!(report.cells_drained && !report.drain_timed_out);
    let restored = runtime::test_node(directory.path(), address).await;
    assert_eq!(
        read(&restored.client, repository, Some(first)).await,
        Summary {
            count: 2,
            starred: false,
            version: 2
        }
    );
    for actor in [second, AccountAuthority::Local] {
        assert_eq!(
            read(&restored.client, repository, Some(actor)).await,
            Summary {
                count: 2,
                starred: true,
                version: 1
            }
        );
    }
    assert_eq!(
        read(&restored.client, repository, None).await,
        Summary {
            count: 2,
            starred: false,
            version: 0
        }
    );
    let NodeOutcome::Stopped(report) = restored
        .node
        .shutdown(ShutdownMode::Preserve)
        .await
        .unwrap()
    else {
        panic!("restored star node did not stop")
    };
    assert!(report.cells_drained && !report.drain_timed_out);
}
