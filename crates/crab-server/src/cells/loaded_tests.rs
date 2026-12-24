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
