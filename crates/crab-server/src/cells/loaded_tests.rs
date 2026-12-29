use super::*;
use crate::cells::runtime::TestRuntime;

#[tokio::test(flavor = "multi_thread")]
async fn a_full_server_keeps_the_cell_of_a_repository_that_it_publishes_to() {
    let runtime = TestRuntime::start_full(2).await;
    let client = &runtime.client;
    let repository = Uuid::now_v7();
    client.initialize(repository).await.unwrap();
    let publishing = client.publishing(repository).unwrap();
    // Other Cells need the room after each look at the epoch.
    let epoch = async || {
        let epoch = client.repository_owner(repository).await.unwrap().epoch;
        for _ in 0..4 {
            client.initialize(Uuid::now_v7()).await.unwrap();
        }
        epoch
    };
    let started = epoch().await;
    assert_eq!(epoch().await, started);
    drop(publishing);
    epoch().await;
    assert!(epoch().await > started);
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_process_learns_that_a_cell_was_unloaded() {
    let runtime = TestRuntime::start_full(2).await;
    let client = &runtime.client;
    let repository = Uuid::now_v7();
    client.initialize(repository).await.unwrap();
    let epoch = client.repository_owner(repository).await.unwrap().epoch;
    let unloaded = client.unloaded(repository, epoch).unwrap();
    assert!(!unloaded.is_cancelled());
    for _ in 0..4 {
        client.initialize(Uuid::now_v7()).await.unwrap();
    }
    let unloaded = tokio::time::timeout(Duration::from_secs(30), unloaded.cancelled());
    unloaded.await.unwrap();
    runtime.shutdown().await.unwrap();
}

#[test]
fn a_cell_that_goes_away_late_leaves_the_next_one_loaded() {
    let cells = Arc::new(LoadedCells::default());
    let repository = Uuid::from_u128(1);
    let first = cells.enter(repository, 1);
    let _next = cells.enter(repository, 2);
    drop(first);
    let unloaded = cells.unloaded(repository, 2).unwrap();
    assert!(!unloaded.is_cancelled());
}

#[test]
fn publications_leave_most_cells_to_others() {
    let publications = Arc::new(Publications::new(8));
    let [first, second, third] = [1, 2, 3].map(Uuid::from_u128);
    let one = publications.enter(first);
    let another = publications.enter(first);
    let _second = publications.enter(second).unwrap();
    drop(one);
    assert!(publications.enter(third).is_none());
    drop(another);
    assert!(publications.enter(third).is_some());
}
