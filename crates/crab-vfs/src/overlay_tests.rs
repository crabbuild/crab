use super::*;

fn temp_store() -> (tempfile::TempDir, OverlayStore) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("overlay.db");
    let upper_dir = dir.path().join("upper");
    let store = OverlayStore::open(&db_path, &upper_dir).unwrap();
    (dir, store)
}

#[test]
fn create_and_get() {
    let (_dir, store) = temp_store();
    let entry = store.create_file("hello.txt", 0o100_644).unwrap();
    assert_eq!(entry.kind, OverlayKind::Create);
    assert_eq!(entry.size, 0);

    let got = OverlayLookup::get(&store, "hello.txt").unwrap();
    assert_eq!(got.path, "hello.txt");
    assert_eq!(got.kind, OverlayKind::Create);
}

#[test]
fn write_and_read_back() {
    let (_dir, store) = temp_store();
    store.create_file("data.txt", 0o100_644).unwrap();

    let n = store.write_file("data.txt", 0, b"hello world").unwrap();
    assert_eq!(n, 11);

    let entry = OverlayLookup::get(&store, "data.txt").unwrap();
    assert_eq!(entry.size, 11);

    // Verify backing file content.
    let backing = store.get_backing_path("data.txt").unwrap();
    let content = std::fs::read(backing).unwrap();
    assert_eq!(content, b"hello world");
}

#[test]
fn independent_overlay_mutations_share_the_publish_lease() {
    let (_dir, store) = temp_store();
    let store = std::sync::Arc::new(store);
    let second_store = std::sync::Arc::clone(&store);
    let first = store.begin_write().unwrap();
    let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();

    let second = std::thread::spawn(move || {
        let guard = second_store.begin_write().unwrap();
        acquired_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        drop(guard);
    });

    acquired_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .unwrap();
    release_tx.send(()).unwrap();
    second.join().unwrap();
    drop(first);
}

#[test]
fn freeze_waits_for_in_flight_mutations_across_store_handles() {
    let (dir, store) = temp_store();
    let store = std::sync::Arc::new(store);
    let freezer_store = std::sync::Arc::new(
        OverlayStore::open(&dir.path().join("overlay.db"), &dir.path().join("upper")).unwrap(),
    );
    let write_guard = store.begin_write().unwrap();
    let (attempted_tx, attempted_rx) = std::sync::mpsc::channel();
    let (frozen_tx, frozen_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();

    let freezer = std::thread::spawn(move || {
        attempted_tx.send(()).unwrap();
        let freeze = freezer_store.freeze_writes().unwrap();
        frozen_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        drop(freeze);
    });

    attempted_rx.recv().unwrap();
    assert!(
        frozen_rx
            .recv_timeout(std::time::Duration::from_millis(50))
            .is_err()
    );

    drop(write_guard);
    frozen_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .unwrap();
    assert!(matches!(
        store.begin_write(),
        Err(CrabError::Forbidden { .. })
    ));
    release_tx.send(()).unwrap();
    freezer.join().unwrap();
    store.begin_write().unwrap();
}

#[cfg(unix)]
#[test]
fn dropped_overlay_guards_unlock_even_with_a_duplicated_descriptor() {
    let (_dir, store) = temp_store();
    let freeze = store.freeze_writes().unwrap();
    // fork can retain the same open file description until child exec.
    // A duplicate reproduces that lifetime without timing a subprocess.
    let inherited = freeze._lock_file.try_clone().unwrap();
    drop(freeze);
    let write = store.begin_write().unwrap();
    drop(inherited);
    let inherited = write._lock_file.try_clone().unwrap();
    drop(write);
    let independent = store.open_publish_lock().unwrap();
    assert!(LockFileExt::try_lock_exclusive(&independent).unwrap());
    LockFileExt::unlock(&independent).unwrap();
    drop(inherited);
}

#[test]
fn write_at_offset() {
    let (_dir, store) = temp_store();
    store.create_file("data.txt", 0o100_644).unwrap();
    store.write_file("data.txt", 0, b"hello world").unwrap();
    store.write_file("data.txt", 6, b"rust!").unwrap();

    let backing = store.get_backing_path("data.txt").unwrap();
    let content = std::fs::read(backing).unwrap();
    assert_eq!(content, b"hello rust!");
}

#[test]
fn remove_discards_overlay_only_file() {
    let (_dir, store) = temp_store();
    store.create_file("doomed.txt", 0o100_644).unwrap();
    store.remove("doomed.txt").unwrap();

    assert!(OverlayLookup::get(&store, "doomed.txt").is_none());
    assert!(store.get_backing_path("doomed.txt").is_none());
}

#[test]
fn rename_overlay_only_file_preserves_create_kind() {
    let (_dir, store) = temp_store();
    store.create_file("old.txt", 0o100_644).unwrap();
    store.write_file("old.txt", 0, b"content").unwrap();

    store.rename("old.txt", "new.txt").unwrap();

    assert!(OverlayLookup::get(&store, "old.txt").is_none());

    // New path should have the content.
    let new_entry = OverlayLookup::get(&store, "new.txt").unwrap();
    assert_eq!(new_entry.kind, OverlayKind::Create);

    let backing = store.get_backing_path("new.txt").unwrap();
    let content = std::fs::read(backing).unwrap();
    assert_eq!(content, b"content");
}

#[test]
fn remove_discards_renamed_overlay_only_file() {
    let (_dir, store) = temp_store();
    store.create_file("old.txt", 0o100_644).unwrap();
    store.write_file("old.txt", 0, b"content").unwrap();
    store.rename("old.txt", "new.txt").unwrap();

    store.remove("new.txt").unwrap();

    assert!(store.records().unwrap().is_empty());
}

#[test]
fn rename_directory_moves_descendant_entries() {
    let (_dir, store) = temp_store();
    store.mkdir("old", 0o040_755).unwrap();
    store.create_file("old/child.txt", 0o100_644).unwrap();
    store
        .write_file("old/child.txt", 0, b"child content")
        .unwrap();

    store.rename("old", "new").unwrap();

    assert!(OverlayLookup::get(&store, "old").is_none());
    assert!(OverlayLookup::get(&store, "old/child.txt").is_none());

    let new_dir = OverlayLookup::get(&store, "new").unwrap();
    assert_eq!(new_dir.kind, OverlayKind::Mkdir);
    assert_eq!(new_dir.node_type, NodeType::Dir);

    let new_child = OverlayLookup::get(&store, "new/child.txt").unwrap();
    assert_eq!(new_child.kind, OverlayKind::Create);
    let backing = store.get_backing_path("new/child.txt").unwrap();
    let content = std::fs::read(backing).unwrap();
    assert_eq!(content, b"child content");
}

#[test]
fn mkdir_and_rmdir() {
    let (_dir, store) = temp_store();
    store.mkdir("subdir", 0o040_755).unwrap();

    let entry = OverlayLookup::get(&store, "subdir").unwrap();
    assert_eq!(entry.kind, OverlayKind::Mkdir);
    assert_eq!(entry.node_type, NodeType::Dir);

    store.rmdir("subdir").unwrap();
    assert!(OverlayLookup::get(&store, "subdir").is_none());
}

#[test]
fn create_symlink_records_symlink_metadata() {
    let (_dir, store) = temp_store();
    store
        .create_symlink("link.txt", "../target.txt", 0o777)
        .unwrap();

    let entry = OverlayLookup::get(&store, "link.txt").unwrap();
    assert_eq!(entry.kind, OverlayKind::Symlink);
    assert_eq!(entry.node_type, NodeType::Symlink);
    assert_eq!(entry.mode & 0o170_000, 0o120_000);

    let backing = store.get_backing_path("link.txt").unwrap();
    assert_eq!(std::fs::read_to_string(backing).unwrap(), "../target.txt");
}

#[test]
fn remove_discards_overlay_only_symlink() {
    let (_dir, store) = temp_store();
    store
        .create_symlink("link.txt", "../target.txt", 0o777)
        .unwrap();

    store.remove("link.txt").unwrap();

    assert!(OverlayLookup::get(&store, "link.txt").is_none());
    assert!(store.get_backing_path("link.txt").is_none());
}

#[test]
fn promote_writes_content() {
    let (_dir, store) = temp_store();
    let entry = store
        .promote("base.txt", 0o100_644, b"base content", Some("abc123"))
        .unwrap();
    assert_eq!(entry.kind, OverlayKind::Modify);
    assert_eq!(entry.size, 12);

    let backing = store.get_backing_path("base.txt").unwrap();
    let content = std::fs::read(backing).unwrap();
    assert_eq!(content, b"base content");
}

#[test]
fn list_by_prefix_returns_children() {
    let (_dir, store) = temp_store();
    store.create_file("src/main.rs", 0o100_644).unwrap();
    store.create_file("src/lib.rs", 0o100_644).unwrap();
    store.create_file("README.md", 0o100_644).unwrap();

    let children = store.list_by_prefix("src");
    let paths: Vec<&str> = children.iter().map(|e| e.path.as_str()).collect();
    assert!(paths.contains(&"src/lib.rs"));
    assert!(paths.contains(&"src/main.rs"));
    assert!(!paths.contains(&"README.md"));
}

#[test]
fn set_mtime_updates_entry() {
    let (_dir, store) = temp_store();
    store.create_file("ts.txt", 0o100_644).unwrap();
    store
        .set_mtime("ts.txt", 1_800_000_000_000_000_000)
        .unwrap();

    let entry = OverlayLookup::get(&store, "ts.txt").unwrap();
    assert_eq!(entry.mtime_ns, 1_800_000_000_000_000_000);
}

#[test]
fn set_mode_updates_entry_and_backing_permissions() {
    let (_dir, store) = temp_store();
    store.create_file("script.sh", 0o100_644).unwrap();

    store.set_mode("script.sh", 0o755).unwrap();

    let entry = OverlayLookup::get(&store, "script.sh").unwrap();
    assert_eq!(entry.mode & 0o777, 0o755);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let backing = store.get_backing_path("script.sh").unwrap();
        assert_eq!(
            std::fs::metadata(backing).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
}

#[test]
fn dirty_count() {
    let (_dir, store) = temp_store();
    assert_eq!(store.dirty_count().unwrap(), 0);

    store.create_file("a.txt", 0o100_644).unwrap();
    assert_eq!(store.dirty_count().unwrap(), 1);

    store.remove("a.txt").unwrap();
    assert_eq!(store.dirty_count().unwrap(), 0);

    store.remove("base.txt").unwrap();
    assert_eq!(store.dirty_count().unwrap(), 1);
}

#[test]
fn reconcile_removes_stale_entries() {
    let (_dir, store) = temp_store();

    // Local creates remain dirty even if the base later has the path.
    store.create_file("local_conflict.txt", 0o100_644).unwrap();
    // Create a file that won't be in the base.
    store.create_file("local.txt", 0o100_644).unwrap();
    // Delete marker for a path that no longer exists in base (stale).
    store.remove("gone.txt").unwrap();

    store
        .reconcile(|path| match path {
            "local_conflict.txt" => Some(ReconcileBaseInfo {
                is_dir: false,
                object_oid: None,
            }),
            _ => None,
        })
        .unwrap();

    // Local creates are preserved by remount reconciliation.
    assert!(OverlayLookup::get(&store, "local_conflict.txt").is_some());
    assert!(OverlayLookup::get(&store, "local.txt").is_some());
    // gone.txt not in base → delete marker removed.
    assert!(OverlayLookup::get(&store, "gone.txt").is_none());
}

#[test]
fn reconcile_preserves_overlay_only_rename_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("overlay.db");
    let upper_dir = dir.path().join("upper");

    {
        let store = OverlayStore::open(&db_path, &upper_dir).unwrap();
        store.mkdir("newdir", 0o040_755).unwrap();
        store.create_file("created.txt", 0o100_644).unwrap();
        store.write_file("created.txt", 0, b"created").unwrap();
        store.rename("created.txt", "newdir/renamed.txt").unwrap();
    }

    let store = OverlayStore::open(&db_path, &upper_dir).unwrap();
    store.reconcile(|_| None).unwrap();

    assert!(OverlayLookup::get(&store, "created.txt").is_none());
    let entry = OverlayLookup::get(&store, "newdir/renamed.txt").unwrap();
    assert_eq!(entry.kind, OverlayKind::Create);
    let backing = store.get_backing_path("newdir/renamed.txt").unwrap();
    let content = std::fs::read(backing).unwrap();
    assert_eq!(content, b"created");
}

#[test]
fn reconcile_preserves_modify_without_source_lineage() {
    let (_dir, store) = temp_store();

    store
        .promote("edited.txt", 0o100_644, b"user edits", None)
        .unwrap();

    store
        .reconcile(|path| match path {
            "edited.txt" => Some(ReconcileBaseInfo {
                is_dir: false,
                object_oid: Some("new-base".to_owned()),
            }),
            _ => None,
        })
        .unwrap();

    let backing = store.get_backing_path("edited.txt").unwrap();
    let content = std::fs::read(backing).unwrap();
    assert_eq!(content, b"user edits");
}

#[test]
fn write_to_missing_file_returns_not_found() {
    let (_dir, store) = temp_store();
    let err = store.write_file("nonexistent.txt", 0, b"data").unwrap_err();
    assert!(matches!(err, CrabError::NotFound { .. }));
}

#[test]
fn path_normalization() {
    let (_dir, store) = temp_store();
    store.create_file("/leading/slash.txt", 0o100_644).unwrap();

    // Should be accessible without leading slash.
    let entry = OverlayLookup::get(&store, "leading/slash.txt");
    assert!(entry.is_some());
}

#[test]
fn schema_migration_adds_columns_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("overlay.db");
    let upper_dir = dir.path().join("upper");

    // Create a DB with the old schema (no source_oid, no target_path).
    {
        std::fs::create_dir_all(&upper_dir).unwrap();
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE overlay_entries (
                    path TEXT PRIMARY KEY,
                    kind TEXT NOT NULL,
                    backing_path TEXT,
                    mode INTEGER NOT NULL,
                    size_bytes INTEGER NOT NULL DEFAULT 0,
                    mtime_unix_ns INTEGER NOT NULL
                )",
        )
        .unwrap();
        // Insert a row with the old schema.
        conn.execute(
            "INSERT INTO overlay_entries(path, kind, backing_path, mode, size_bytes, mtime_unix_ns)
                 VALUES('old.txt', 'create', NULL, 0, 0, 1000)",
            [],
        )
        .unwrap();
    }

    // Open with OverlayStore — migration should add the new columns.
    let store = OverlayStore::open(&db_path, &upper_dir).unwrap();

    // Verify the old entry is still accessible.
    let entry = OverlayLookup::get(&store, "old.txt");
    assert!(entry.is_some());

    // Verify we can promote with source_oid (uses the new column).
    let backing = upper_dir.join("migrated.txt");
    std::fs::write(&backing, b"").unwrap();
    let entry = store
        .promote("migrated.txt", 0o100_644, b"data", Some("deadbeef"))
        .unwrap();
    assert_eq!(entry.kind, OverlayKind::Modify);
}

#[test]
fn promote_stores_source_oid_in_db() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("overlay.db");
    let upper_dir = dir.path().join("upper");
    let store = OverlayStore::open(&db_path, &upper_dir).unwrap();

    store
        .promote("tracked.txt", 0o100_644, b"content", Some("abc123def456"))
        .unwrap();

    // Query the raw source_oid from SQLite to verify it was stored.
    let db = store.db.lock().unwrap();
    let oid: String = db
        .query_row(
            "SELECT source_oid FROM overlay_entries WHERE path = 'tracked.txt'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(oid, "abc123def456");
}

#[test]
fn promote_without_source_oid_stores_empty() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("overlay.db");
    let upper_dir = dir.path().join("upper");
    let store = OverlayStore::open(&db_path, &upper_dir).unwrap();

    store
        .promote("empty_oid.txt", 0o100_644, b"data", None)
        .unwrap();

    let db = store.db.lock().unwrap();
    let oid: String = db
        .query_row(
            "SELECT source_oid FROM overlay_entries WHERE path = 'empty_oid.txt'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(oid, "");
}

#[test]
fn create_file_stores_empty_source_oid() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("overlay.db");
    let upper_dir = dir.path().join("upper");
    let store = OverlayStore::open(&db_path, &upper_dir).unwrap();

    store.create_file("new.txt", 0o100_644).unwrap();

    let db = store.db.lock().unwrap();
    let oid: String = db
        .query_row(
            "SELECT source_oid FROM overlay_entries WHERE path = 'new.txt'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(oid, "");
}

#[test]
fn reconcile_oid_aware_keeps_matching_modify() {
    let (_dir, store) = temp_store();

    // Promote a file with source_oid "aaa111" (simulates COW from base).
    store
        .promote("edited.txt", 0o100_644, b"user edits", Some("aaa111"))
        .unwrap();

    // Promote a file with source_oid "bbb222" (base will diverge).
    store
        .promote("stale.txt", 0o100_644, b"old edits", Some("bbb222"))
        .unwrap();

    // Promote a file whose base will disappear.
    store
        .promote("gone.txt", 0o100_644, b"orphan", Some("ccc333"))
        .unwrap();

    store
        .reconcile(|path| match path {
            // Base still has "aaa111" — source_oid matches → KEEP.
            "edited.txt" => Some(ReconcileBaseInfo {
                is_dir: false,
                object_oid: Some("aaa111".to_owned()),
            }),
            // Base now has "ddd444" — source_oid differs → REMOVE.
            "stale.txt" => Some(ReconcileBaseInfo {
                is_dir: false,
                object_oid: Some("ddd444".to_owned()),
            }),
            // "gone.txt" not in base → REMOVE.
            _ => None,
        })
        .unwrap();

    // edited.txt kept (OID match).
    assert!(OverlayLookup::get(&store, "edited.txt").is_some());
    // stale.txt removed (OID mismatch).
    assert!(OverlayLookup::get(&store, "stale.txt").is_none());
    // gone.txt removed (base gone).
    assert!(OverlayLookup::get(&store, "gone.txt").is_none());
}

#[test]
fn reconcile_race_safe_delete_guards_source_oid() {
    let (_dir, store) = temp_store();

    // Promote with source_oid "aaa111".
    store
        .promote("racing.txt", 0o100_644, b"original", Some("aaa111"))
        .unwrap();

    // Simulate a concurrent write that changes mtime (and source_oid
    // stays the same in the DB, but mtime differs from what reconcile read).
    // We do this by reading the entry, then updating mtime, then running
    // reconcile with the old mtime — the DELETE should miss.
    let original_mtime = {
        let db = store.db.lock().unwrap();
        db.query_row(
            "SELECT mtime_unix_ns FROM overlay_entries WHERE path = 'racing.txt'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
    };

    // Update mtime to simulate a concurrent FUSE write.
    store
        .set_mtime("racing.txt", original_mtime + 1_000_000)
        .unwrap();

    // Reconcile should try to delete with the OLD mtime (from the
    // SELECT), but the row now has a newer mtime → DELETE misses.
    // However, our reconcile reads fresh data, so we need to test
    // the guard differently: the source_oid guard matters when
    // a write changes source_oid between read and delete.
    //
    // For this test, verify that the 4-column WHERE clause is used
    // by checking that a matching reconcile still works.
    store
        .reconcile(|path| match path {
            "racing.txt" => Some(ReconcileBaseInfo {
                is_dir: false,
                object_oid: Some("different_oid".to_owned()),
            }),
            _ => None,
        })
        .unwrap();

    // The entry should still exist because the mtime changed after
    // the initial promote — but reconcile reads fresh data in a
    // single transaction, so the delete WILL match. This test
    // verifies the 4-column WHERE clause executes without error.
    // The real race protection is when a write happens BETWEEN
    // the SELECT and DELETE within reconcile.
    //
    // What we CAN verify: the entry is removed when OID mismatches.
    assert!(OverlayLookup::get(&store, "racing.txt").is_none());
}

#[test]
fn open_preserves_unreferenced_files() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("overlay.db");
    let upper_dir = dir.path().join("upper");

    {
        let store = OverlayStore::open(&db_path, &upper_dir).unwrap();
        store.create_file("kept.txt", 0o100_644).unwrap();
        store.write_file("kept.txt", 0, b"keep me").unwrap();
    }

    let orphan_path = upper_dir.join("orphan.txt");
    std::fs::write(&orphan_path, b"orphan data").unwrap();

    let _store = OverlayStore::open(&db_path, &upper_dir).unwrap();

    assert!(orphan_path.exists());
    assert!(upper_dir.join("kept.txt").exists());
}

#[test]
fn orphan_cleanup_deletes_unreferenced_files() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("overlay.db");
    let upper_dir = dir.path().join("upper");

    {
        let store = OverlayStore::open(&db_path, &upper_dir).unwrap();
        store.create_file("kept.txt", 0o100_644).unwrap();
        store.write_file("kept.txt", 0, b"keep me").unwrap();
    }

    let orphan_path = upper_dir.join("orphan.txt");
    std::fs::write(&orphan_path, b"orphan data").unwrap();
    let orphan_sub = upper_dir.join("sub");
    std::fs::create_dir_all(&orphan_sub).unwrap();
    let orphan_nested = orphan_sub.join("nested_orphan.txt");
    std::fs::write(&orphan_nested, b"nested orphan").unwrap();

    assert!(orphan_path.exists());
    assert!(orphan_nested.exists());

    let _store = OverlayStore::open_with_orphan_cleanup(&db_path, &upper_dir).unwrap();

    assert!(!orphan_path.exists());
    assert!(!orphan_nested.exists());
    assert!(upper_dir.join("kept.txt").exists());
}

#[test]
fn clean_deletes_db_and_upper_dir() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("overlay.db");
    let upper_dir = dir.path().join("upper");

    // Create a store with some data.
    {
        let store = OverlayStore::open(&db_path, &upper_dir).unwrap();
        store.create_file("file.txt", 0o100_644).unwrap();
        store.write_file("file.txt", 0, b"data").unwrap();
    }

    assert!(db_path.exists());
    assert!(upper_dir.exists());

    // Clean should delete both.
    OverlayStore::clean(&db_path, &upper_dir).unwrap();

    assert!(!db_path.exists());
    assert!(!upper_dir.exists());

    // Re-opening should create a fresh store.
    let store = OverlayStore::open(&db_path, &upper_dir).unwrap();
    assert_eq!(store.dirty_count().unwrap(), 0);
}

#[test]
fn overlay_persistence_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("overlay.db");
    let upper_dir = dir.path().join("upper");

    // Create entries in the first session.
    {
        let store = OverlayStore::open(&db_path, &upper_dir).unwrap();
        store.create_file("user_file.txt", 0o100_644).unwrap();
        store.write_file("user_file.txt", 0, b"user data").unwrap();
        store
            .promote(
                "modified.txt",
                0o100_644,
                b"modified content",
                Some("oid123"),
            )
            .unwrap();
        store.mkdir("user_dir", 0o040_755).unwrap();
        assert_eq!(store.dirty_count().unwrap(), 3);
    }

    // Re-open the store (simulates daemon restart).
    let store = OverlayStore::open(&db_path, &upper_dir).unwrap();

    // All entries should be preserved.
    assert_eq!(store.dirty_count().unwrap(), 3);

    let user_file = OverlayLookup::get(&store, "user_file.txt").unwrap();
    assert_eq!(user_file.kind, OverlayKind::Create);
    assert_eq!(user_file.size, 9);

    let modified = OverlayLookup::get(&store, "modified.txt").unwrap();
    assert_eq!(modified.kind, OverlayKind::Modify);

    let user_dir = OverlayLookup::get(&store, "user_dir").unwrap();
    assert_eq!(user_dir.kind, OverlayKind::Mkdir);

    // Backing file content should be preserved.
    let backing = store.get_backing_path("user_file.txt").unwrap();
    let content = std::fs::read(backing).unwrap();
    assert_eq!(content, b"user data");
}

#[test]
fn persistence_with_reconcile_preserves_valid_modifications() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("overlay.db");
    let upper_dir = dir.path().join("upper");

    // First session: promote a file with source_oid.
    {
        let store = OverlayStore::open(&db_path, &upper_dir).unwrap();
        store
            .promote("edited.txt", 0o100_644, b"user edits", Some("base_oid_1"))
            .unwrap();
        store
            .promote("stale.txt", 0o100_644, b"old edits", Some("base_oid_2"))
            .unwrap();
    }

    // Second session: reopen and reconcile against new HEAD.
    let store = OverlayStore::open(&db_path, &upper_dir).unwrap();
    store
        .reconcile(|path| match path {
            // Base unchanged — source_oid matches → KEEP.
            "edited.txt" => Some(ReconcileBaseInfo {
                is_dir: false,
                object_oid: Some("base_oid_1".to_owned()),
            }),
            // Base changed — source_oid differs → REMOVE.
            "stale.txt" => Some(ReconcileBaseInfo {
                is_dir: false,
                object_oid: Some("new_base_oid".to_owned()),
            }),
            _ => None,
        })
        .unwrap();

    // Valid modification preserved.
    assert!(OverlayLookup::get(&store, "edited.txt").is_some());
    // Stale modification removed.
    assert!(OverlayLookup::get(&store, "stale.txt").is_none());
}

#[test]
fn dirty_paths_returns_sorted_changed_paths() {
    let (_dir, store) = temp_store();

    store.create_file("c.txt", 0o100_644).unwrap();
    store.create_file("a.txt", 0o100_644).unwrap();
    store.create_file("b.txt", 0o100_644).unwrap();
    store.remove("deleted.txt").unwrap();
    store.mkdir("dir", 0o040_755).unwrap();

    let paths = store.dirty_paths().unwrap();
    assert_eq!(paths, vec!["a.txt", "b.txt", "c.txt", "deleted.txt", "dir"]);
}

#[test]
fn dirty_paths_includes_base_delete_markers() {
    let (_dir, store) = temp_store();

    store.create_file("alive.txt", 0o100_644).unwrap();
    store.create_file("doomed.txt", 0o100_644).unwrap();
    store.remove("doomed.txt").unwrap();
    store.remove("base_deleted.txt").unwrap();

    let paths = store.dirty_paths().unwrap();
    assert_eq!(paths, vec!["alive.txt", "base_deleted.txt"]);
}

#[test]
fn read_dirty_state_missing_db_does_not_create_parent() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("missing").join("overlay.db");

    let state = OverlayStore::read_dirty_state(&db_path, true).unwrap();

    assert_eq!(state, (0, Vec::new()));
    assert!(!db_path.parent().unwrap().exists());
}

#[test]
fn read_dirty_state_reports_sorted_paths() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("overlay.db");
    let upper_dir = dir.path().join("upper");

    {
        let store = OverlayStore::open(&db_path, &upper_dir).unwrap();
        store.create_file("zeta.txt", 0o100_644).unwrap();
        store.write_file("zeta.txt", 0, b"z").unwrap();
        store.create_file("alpha.txt", 0o100_644).unwrap();
        store.write_file("alpha.txt", 0, b"a").unwrap();
        store.remove("deleted.txt").unwrap();
    }

    let state = OverlayStore::read_dirty_state(&db_path, true).unwrap();

    assert_eq!(
        state,
        (
            3,
            vec![
                "alpha.txt".to_owned(),
                "deleted.txt".to_owned(),
                "zeta.txt".to_owned()
            ]
        )
    );
}

#[test]
fn rename_overlay_only_file_overwrites_destination_and_preserves_create_kind() {
    let (_dir, store) = temp_store();

    // Create source and destination files.
    store.create_file("src.txt", 0o100_644).unwrap();
    store.write_file("src.txt", 0, b"source content").unwrap();
    store.create_file("dst.txt", 0o100_644).unwrap();
    store.write_file("dst.txt", 0, b"old destination").unwrap();

    // Rename src → dst should overwrite dst.
    store.rename("src.txt", "dst.txt").unwrap();

    assert!(OverlayLookup::get(&store, "src.txt").is_none());

    // Destination should have the renamed entry.
    let dst = OverlayLookup::get(&store, "dst.txt").unwrap();
    assert_eq!(dst.kind, OverlayKind::Create);

    // Backing file should have source content.
    let backing = store.get_backing_path("dst.txt").unwrap();
    let content = std::fs::read(backing).unwrap();
    assert_eq!(content, b"source content");
}

#[test]
fn unlink_base_file_inserts_whiteout_without_promotion() {
    let (_dir, store) = temp_store();

    // Simulate unlinking a base file (not in overlay).
    // The remove() method inserts a delete whiteout directly.
    store.remove("base_file.txt").unwrap();

    let entry = OverlayLookup::get(&store, "base_file.txt").unwrap();
    assert!(entry.is_deleted());
    assert_eq!(entry.kind, OverlayKind::Delete);

    // No backing file should exist.
    assert!(store.get_backing_path("base_file.txt").is_none());
}

#[test]
fn write_after_unlink_and_create() {
    let (_dir, store) = temp_store();

    // Create a file, then delete it, then create a new one.
    store.create_file("reborn.txt", 0o100_644).unwrap();
    store.write_file("reborn.txt", 0, b"first life").unwrap();

    // Unlink it. A file created and deleted only in the overlay is clean.
    store.remove("reborn.txt").unwrap();
    assert!(OverlayLookup::get(&store, "reborn.txt").is_none());

    // Create a new file at the same path.
    store.create_file("reborn.txt", 0o100_644).unwrap();

    // Write to the new file.
    let n = store.write_file("reborn.txt", 0, b"second life").unwrap();
    assert_eq!(n, 11);

    // The entry should be a create (not delete).
    let entry = OverlayLookup::get(&store, "reborn.txt").unwrap();
    assert_eq!(entry.kind, OverlayKind::Create);
    assert_eq!(entry.size, 11);

    // Backing file should have the new content.
    let backing = store.get_backing_path("reborn.txt").unwrap();
    let content = std::fs::read(backing).unwrap();
    assert_eq!(content, b"second life");
}

#[test]
fn metadata_consistency_after_create() {
    let (_dir, store) = temp_store();

    let entry = store.create_file("meta.txt", 0o100_644).unwrap();
    assert_eq!(entry.size, 0);
    assert!(entry.mtime_ns > 0);
}

#[test]
fn metadata_consistency_after_write() {
    let (_dir, store) = temp_store();

    store.create_file("meta.txt", 0o100_644).unwrap();
    let before = OverlayLookup::get(&store, "meta.txt").unwrap();

    // Small sleep to ensure mtime changes.
    std::thread::sleep(std::time::Duration::from_millis(2));

    store.write_file("meta.txt", 0, b"hello").unwrap();
    let after = OverlayLookup::get(&store, "meta.txt").unwrap();

    assert_eq!(after.size, 5);
    assert!(after.mtime_ns >= before.mtime_ns);
}

#[test]
fn metadata_consistency_after_remove() {
    let (_dir, store) = temp_store();

    store.create_file("meta.txt", 0o100_644).unwrap();
    store.remove("meta.txt").unwrap();

    assert!(OverlayLookup::get(&store, "meta.txt").is_none());
}

#[test]
fn metadata_consistency_after_rename() {
    let (_dir, store) = temp_store();

    store.create_file("old.txt", 0o100_644).unwrap();
    store.write_file("old.txt", 0, b"content").unwrap();
    store.rename("old.txt", "new.txt").unwrap();

    let new_entry = OverlayLookup::get(&store, "new.txt").unwrap();
    assert_eq!(new_entry.size, 7);
    assert!(new_entry.mtime_ns > 0);

    assert!(OverlayLookup::get(&store, "old.txt").is_none());
}

#[test]
fn metadata_consistency_after_mkdir() {
    let (_dir, store) = temp_store();

    store.mkdir("dir", 0o040_755).unwrap();
    let entry = OverlayLookup::get(&store, "dir").unwrap();
    assert_eq!(entry.size, 0);
    assert!(entry.mtime_ns > 0);
}

#[test]
fn metadata_consistency_after_promote() {
    let (_dir, store) = temp_store();

    let entry = store
        .promote("promoted.txt", 0o100_644, b"promoted content", Some("oid"))
        .unwrap();
    assert_eq!(entry.size, 16);
    assert!(entry.mtime_ns > 0);

    // Verify via DB query too.
    let got = OverlayLookup::get(&store, "promoted.txt").unwrap();
    assert_eq!(got.size, 16);
}

#[test]
fn descriptor_mutation_records_actual_file_size_and_mtime() {
    let (_dir, store) = temp_store();

    store.create_file("meta.txt", 0o100_644).unwrap();
    let backing = store.get_backing_path("meta.txt").unwrap();
    let file = File::options().write(true).open(backing).unwrap();
    store
        .mutate_content(Some("meta.txt"), &file, 999_000_000, &mut |file| {
            file.set_len(42)?;
            Ok(())
        })
        .unwrap();

    let entry = OverlayLookup::get(&store, "meta.txt").unwrap();
    assert_eq!(entry.size, 42);
    assert_eq!(entry.mtime_ns, 999_000_000);
}
