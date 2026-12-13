use super::*;

#[test]
fn inspection_rejects_writes_and_requires_exclusion_for_an_absent_wal() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let path = root.join("entry");
    let writer =
        super::super::open_database(&root, &path, DatabaseMode::Create, Duration::ZERO).unwrap();
    writer
        .execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE entries(value); INSERT INTO entries VALUES(1)",
        )
        .unwrap();
    drop(writer);
    let reader =
        super::super::open_database(&root, &path, DatabaseMode::ReadOnly, Duration::ZERO).unwrap();
    let context = &reader.registration._context;
    assert!(context.open(c"entry-wal", true, false, false).is_err());
    assert_eq!(
        reader
            .query_row("SELECT value FROM entries", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert!(
        context
            .open(c"entry-wal", true, false, false)
            .unwrap()
            .is_none()
    );
    assert!(context.open(c"entry-journal", true, false, false).is_err());
    assert_eq!(
        context.unlink(&c"entry".to_owned()),
        Err(ffi::SQLITE_READONLY)
    );
    assert!(matches!(
        SharedMemory::open(context),
        Err(ffi::SQLITE_READONLY)
    ));
    for sql in ["INSERT INTO entries VALUES(2)", "PRAGMA user_version=7"] {
        assert_eq!(
            reader.execute_batch(sql).unwrap_err().sqlite_error_code(),
            Some(rusqlite::ErrorCode::ReadOnly)
        );
    }

    let mut file: *mut ffi::sqlite3_file = ptr::null_mut();
    // SAFETY: FILE_POINTER returns this live connection's main sqlite3_file;
    // it stays owned by reader throughout the synchronous callback probes.
    assert_eq!(
        unsafe {
            ffi::sqlite3_file_control(
                reader.handle(),
                c"main".as_ptr(),
                ffi::SQLITE_FCNTL_FILE_POINTER,
                ptr::from_mut(&mut file).cast(),
            )
        },
        ffi::SQLITE_OK
    );
    assert!(!file.is_null());
    // SAFETY: SQLite returned its valid file and method table; both input
    // buffers have the lengths required by these callbacks.
    unsafe {
        let methods = &*(*file).pMethods;
        assert_eq!(
            methods.xWrite.unwrap()(file, b"x".as_ptr().cast(), 1, 0),
            ffi::SQLITE_READONLY
        );
        assert_eq!(methods.xTruncate.unwrap()(file, 0), ffi::SQLITE_READONLY);
    }
    drop(reader);
    assert!(!root.join("entry-wal").exists());
    assert!(!root.join("entry-shm").exists());
}

#[test]
fn close_releases_sqlite_locks_even_when_generation_retains_the_main_description() {
    use super::super::locking::{PENDING, UNLOCK, WRITE_LOCK, conflicting_lock, lock};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let path = root.join("entry");
    let connection = super::super::open_database(
        &root,
        &path,
        crate::private_fs::DatabaseMode::Create,
        Duration::ZERO,
    )
    .unwrap();
    let context = &connection.registration._context;
    let file = context
        .open(c"entry", false, false, false)
        .unwrap()
        .unwrap();
    let probe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    lock(&file, WRITE_LOCK, PENDING, 1).unwrap();
    assert_eq!(conflicting_lock(&probe, PENDING, 1).unwrap(), WRITE_LOCK);
    let state = Box::new(FileState {
        file: Some(file),
        context: ptr::from_ref(context.as_ref()),
        name: c"entry".to_owned(),
        locks: DatabaseLock::default(),
        shm: None,
        read_only: false,
        persist_wal: false,
        sync_directory: false,
    });
    let mut raw = SqlFile {
        base: ffi::sqlite3_file {
            pMethods: &super::super::file::METHODS,
        },
        state: Box::into_raw(state),
    };
    // SAFETY: the fixture transfers one complete FileState to the ordinary
    // close callback; the registration/context and retained main stay live.
    assert_eq!(
        unsafe { close(ptr::from_mut(&mut raw).cast()) },
        ffi::SQLITE_OK
    );
    assert_eq!(conflicting_lock(&probe, PENDING, 1).unwrap(), UNLOCK);
}

#[test]
fn private_namespace_creation_and_removal_share_the_same_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    Directory::root(&root, true).unwrap();
    let start = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            let start = &start;
            let root = &root;
            scope.spawn(move || {
                let connection = super::super::open_database(
                    root,
                    &root.join("entry"),
                    crate::private_fs::DatabaseMode::Create,
                    Duration::from_secs(5),
                )
                .unwrap();
                let context = &connection.registration._context;
                start.wait();
                for _ in 0..100 {
                    let result = context.open(c"entry-journal", true, false, false);
                    assert!(result.is_ok(), "{result:?}");
                    let _ = context.unlink(&c"entry-journal".to_owned());
                }
            });
        }
    });
}
