use super::*;

#[cfg(all(feature = "remote-client", feature = "local-cache"))]
#[tokio::test]
async fn anonymous_response_keeps_identity_until_its_final_handle_closes() {
    use std::io::Write as _;

    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("cache");
    let catalog = CacheCatalog::new(root.clone(), None);
    let reservation = catalog
        .reserve(&root.join("responses/.streamed-object"), 7)
        .await
        .unwrap()
        .unwrap();
    let (mut file, reservation) = reservation.anonymous_file().await.unwrap();
    file.write_all(b"payload").unwrap();
    let pinned = PinnedRoot::open(&root).unwrap();
    let connection = super::super::open_catalog(&pinned, &root.join(CATALOG_FILE)).unwrap();
    let count = || {
        connection
            .query_row("SELECT count(*) FROM pending_files", [], |row| {
                row.get::<_, u64>(0)
            })
            .unwrap()
    };
    let active = count();
    drop(file);
    drop(reservation);
    assert_eq!((active, count()), (1, 0));
}

#[tokio::test]
async fn rejected_identity_record_never_exposes_payload_or_leaks_reservation() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("cache");
    let pinned = PinnedRoot::create(&root).unwrap();
    let catalog = CacheCatalog::new(root.clone(), None);
    let directory = root.join("chunks/aa");
    let destination = directory.join("a".repeat(64));
    let reservation = catalog.reserve(&destination, 7).await.unwrap().unwrap();
    let connection = super::super::open_catalog(&pinned, &root.join(CATALOG_FILE)).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER reject_identity BEFORE INSERT ON pending_files
                 BEGIN SELECT RAISE(ABORT, 'identity record unavailable'); END;",
        )
        .unwrap();
    drop(connection);

    let rejected = reservation.write(b"payload").await.is_err();
    let reserved = CacheCatalog::read_only_stats(&root)
        .unwrap()
        .reservations_bytes;
    assert_eq!(
        (
            rejected,
            reserved,
            destination.exists(),
            std::fs::read_dir(directory).unwrap().count(),
        ),
        (true, 0, false, 0)
    );
}

#[tokio::test]
async fn invalid_journal_identity_keeps_temporary_and_allows_payload_cleanup() {
    for identity in ["x'FF'", "'not-a-blob'", "zeroblob(257)"] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("cache");
        let pinned = PinnedRoot::create(&root).unwrap();
        let connection = super::super::open_catalog(&pinned, &root.join(CATALOG_FILE)).unwrap();
        let pending = "chunks/aa/.tmp-unreadable";
        let payload = format!("chunks/aa/{}", "a".repeat(64));
        for (path, bytes) in [
            (pending, b"retain".as_slice()),
            (payload.as_str(), b"data".as_slice()),
        ] {
            crate::private_fs::atomic_write(&root, &root.join(path), bytes)
                .await
                .unwrap();
        }
        connection
            .execute(
                &format!("INSERT INTO pending_files VALUES (?1, 'fixture', ?2, {identity})"),
                params![pending, std::process::id()],
            )
            .unwrap();
        drop(connection);
        let report = crate::clean_cache(&root, false, &tokio_util::sync::CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(report.files_removed, 1);
        assert_eq!(std::fs::read(root.join(pending)).unwrap(), b"retain");
    }
}
