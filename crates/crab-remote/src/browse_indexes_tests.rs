use super::*;
use crab_metadata::capsule_protocol::{
    Capsule, CapsuleRefEdit, CapsuleTransaction, load_browse_indexes,
};

async fn fixture() -> StoreLayout<Store> {
    let layout = StoreLayout::new(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "browse-publication".to_owned(),
    );
    crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    layout
}

#[test]
fn stored_first_page_restores_exact_rows_and_shared_commits() {
    let oid = |byte: u8| ObjectId::from_bytes_or_panic(&[byte; 20]);
    let entry = |name: &'static [u8], byte, mode: EntryMode| TreeEntry {
        path: GitPath::new(name).unwrap(),
        oid: oid(byte),
        mode,
        kind: mode.kind(),
        size: None,
    };
    let commit = |byte, message: &'static [u8]| CommitSummary {
        oid: oid(byte),
        author: bytes::Bytes::from_static(b"\xffauthor"),
        author_seconds: 7,
        message: bytes::Bytes::from_static(message),
    };
    let page = RootPage {
        commit: oid(1),
        entries: vec![
            entry(b"a", 2, EntryMode::Regular),
            entry(b"b\xff", 3, EntryMode::Tree),
            entry(b"c", 4, EntryMode::Symlink),
        ],
        commits: vec![commit(1, b"head"), commit(5, b"older"), commit(1, b"head")],
    };
    let record = page.record().unwrap();
    let restored =
        RootPage::from_record(&protocol::FirstPage::decode(&record.encode().unwrap()).unwrap())
            .unwrap();
    let mut moved = page.entries.clone();
    moved[1].oid = oid(9);
    assert_eq!(
        (
            record.commits().len(),
            restored.entries == page.entries && restored.commits == page.commits,
            restored.answers(oid(1), &page.entries),
            restored.answers(oid(1), &moved),
            restored.answers(oid(1), &page.entries[..2]),
            restored.answers(oid(5), &page.entries),
        ),
        (2, true, true, false, false, false)
    );
}

#[tokio::test]
async fn expired_builder_cannot_replace_same_state_complete_publication() {
    let layout = fixture().await;
    let root = load_root(&layout).await.unwrap();
    let activity = read_activity_from_root(&layout, &root).await.unwrap();
    let partial =
        BrowseIndexes::new(activity.state_digest().to_owned(), "2".repeat(64), None).unwrap();
    let cancel = CancellationToken::new();
    let first = publish_current(&layout, &partial, None, &cancel)
        .await
        .unwrap()
        .unwrap();
    let complete = BrowseIndexes::new(
        partial.state_digest().to_owned(),
        "2".repeat(64),
        Some("3".repeat(64)),
    )
    .unwrap();
    publish_current(&layout, &complete, Some(first.clone()), &cancel)
        .await
        .unwrap();
    let stale = publish_current(&layout, &partial, Some(first), &cancel).await;
    assert!(matches!(
        stale,
        Err(Error::Storage(StorageError::StateConflict { .. }))
    ));
    assert_eq!(load_browse_indexes(&layout).await.unwrap(), Some(complete));
}

#[tokio::test]
async fn ref_only_publication_fences_a_captured_graph_and_cancelled_builder() {
    let layout = fixture().await;
    let root = load_root(&layout).await.unwrap();
    let activity = read_activity_from_root(&layout, &root).await.unwrap();
    let partial =
        BrowseIndexes::new(activity.state_digest().to_owned(), "2".repeat(64), None).unwrap();
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        publish_current(&layout, &partial, None, &cancelled)
            .await
            .unwrap()
            .is_none()
    );
    // This exercises control publication, independently of the producer's
    // Git dependency proof. No derived record can confer ref authority.
    let transaction = CapsuleTransaction::new(
        root.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/tags/tip",
            None,
            Some("4".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
    crab_write::capsule_protocol::publish(&layout, root, &transaction, capsule)
        .await
        .unwrap();
    assert!(
        publish_current(&layout, &partial, None, &CancellationToken::new())
            .await
            .unwrap()
            .is_none()
    );
    assert!(load_browse_indexes(&layout).await.unwrap().is_none());
}
