use super::*;
use crate::cells::runtime::TestRuntime;

#[test]
fn reservation_prepares_only_header_and_changed_rows_even_with_populated_shards() {
    let mut heads: Heads = (0..=ROW_SHARDS)
        .map(|i| (Partition::Rows(i), Head::default()))
        .collect();
    heads.get_mut(&Partition::Rows(2)).unwrap().generation = 3;
    let mut changes = BTreeSet::from([Partition::Rows(1)]);
    let recheck = fence_rows(&heads, &mut changes, WriteScope::Reservation);
    assert_eq!(
        changes,
        BTreeSet::from([Partition::Rows(0), Partition::Rows(1)])
    );
    assert_eq!(recheck.len(), usize::from(ROW_SHARDS - 1));
    assert_eq!(recheck[&Partition::Rows(2)], 3);
    assert_eq!(recheck[&Partition::Rows(3)], 0);
}

#[test]
fn collection_guards_existing_and_changed_rows_and_rechecks_empty_rows() {
    let mut heads: Heads = (0..=ROW_SHARDS)
        .map(|i| (Partition::Rows(i), Head::default()))
        .collect();
    heads
        .get_mut(&Partition::Rows(2))
        .unwrap()
        .pages
        .push("record".into());
    heads.get_mut(&Partition::Rows(3)).unwrap().generation = 4;
    let mut changes = BTreeSet::from([Partition::Rows(1)]);
    let recheck = fence_rows(&heads, &mut changes, WriteScope::Collection);
    assert_eq!(
        changes,
        BTreeSet::from([Partition::Rows(0), Partition::Rows(1), Partition::Rows(2)])
    );
    assert_eq!(recheck.len(), usize::from(ROW_SHARDS - 2));
    assert_eq!(recheck[&Partition::Rows(3)], 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn first_insert_since_capture_aborts_reservation_and_releases_header() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let runtime = TestRuntime::start(listener.local_addr().unwrap()).await;
    let client = &runtime.client;
    let header = Partition::Rows(0);
    let row = Partition::Rows(1);
    for partition in [header, row] {
        client
            .initialize(Address::Catalog(partition))
            .await
            .unwrap();
    }
    let first_write = transaction::Write {
        expected: 0,
        inline: Vec::new(),
        next: Some(Head {
            generation: 1,
            changes: 1,
            pages: Vec::new(),
        }),
    };
    let guard = transaction::Write {
        expected: 0,
        inline: Vec::new(),
        next: None,
    };
    // A competing writer used the header as a guard, leaving its generation unchanged.
    let competing = BTreeMap::from([(header, guard), (row, first_write.clone())]);
    assert!(publish(client, competing, BTreeMap::new()).await.unwrap());
    let update = BTreeMap::from([(header, first_write)]);
    assert!(
        !publish(client, update.clone(), BTreeMap::from([(row, 0)]))
            .await
            .unwrap()
    );
    assert_eq!(read_head(client, header).await.unwrap(), Head::default());
    assert!(
        publish(client, update, BTreeMap::from([(row, 1)]))
            .await
            .unwrap()
    );
    runtime.shutdown().await.unwrap();
}
