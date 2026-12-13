use super::*;
use std::os::unix::fs::{PermissionsExt as _, symlink};

#[test]
fn rollback_after_root_replacement_preserves_replacement_files() {
    assert_replacement_files_survive(true);
}

#[test]
fn connection_drop_after_root_replacement_preserves_replacement_files() {
    assert_replacement_files_survive(false);
}

fn assert_replacement_files_survive(explicit_rollback: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let path = root.join("database.sqlite");
    let connection = open_database(&root, &path, DatabaseMode::Create, Duration::ZERO).unwrap();
    connection.execute_batch("CREATE TABLE values_table(value INTEGER); INSERT INTO values_table VALUES (1); BEGIN IMMEDIATE; INSERT INTO values_table VALUES (2);").unwrap();
    assert!(root.join("database.sqlite-journal").exists());
    std::fs::rename(&root, tmp.path().join("moved")).unwrap();
    Directory::root(&root, true).unwrap();
    let journal = root.join("database.sqlite-journal");
    std::fs::write(&path, b"replacement database").unwrap();
    std::fs::write(&journal, b"replacement journal").unwrap();
    if explicit_rollback {
        // Failing closed after replacement is permitted; mutating the
        // new root is not, regardless of the rollback's return value.
        let _ = connection.execute_batch("ROLLBACK");
    }
    drop(connection);
    assert_eq!(std::fs::read(&path).unwrap(), b"replacement database");
    assert_eq!(std::fs::read(&journal).unwrap(), b"replacement journal");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn ofd_reservations_interoperate_with_native_sqlite_across_processes() {
    use std::os::fd::AsRawFd as _;

    const CHILD_PATH: &str = "CRAB_TEST_SQLITE_OFD_PATH";
    const CHILD_MODE: &str = "CRAB_TEST_SQLITE_OFD_MODE";
    fn reserve(file: &std::fs::File) -> io::Result<()> {
        // SAFETY: flock contains only integer fields; zero is valid for
        // its unused fields, including the required OFD l_pid value.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = libc::F_WRLCK as _;
        lock.l_whence = libc::SEEK_SET as _;
        lock.l_start = 0x4000_0001;
        lock.l_len = 1;
        // SAFETY: the descriptor and flock are live; this is a nonblocking
        // reservation on SQLite's documented RESERVED byte.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &lock) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    fn native(path: &Path) -> Connection {
        let connection = Connection::open(path).unwrap();
        connection.busy_timeout(Duration::ZERO).unwrap();
        connection
    }
    fn child(path: &Path, mode: &str) {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "private_fs::platform::database::tests::ofd_reservations_interoperate_with_native_sqlite_across_processes"])
            .env_clear()
            .env(CHILD_PATH, path)
            .env(CHILD_MODE, mode)
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    if let Some(path) = std::env::var_os(CHILD_PATH) {
        let path = std::path::PathBuf::from(path);
        if std::env::var(CHILD_MODE).unwrap() == "native" {
            let error = native(&path).execute_batch("BEGIN IMMEDIATE").unwrap_err();
            assert_eq!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy)
            );
        } else {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap();
            let error = reserve(&file).unwrap_err();
            assert!(matches!(
                error.raw_os_error(),
                Some(libc::EACCES | libc::EAGAIN)
            ));
        }
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let path = root.join("database.sqlite");
    let connection = open_database(&root, &path, DatabaseMode::Create, Duration::ZERO).unwrap();
    connection
        .execute_batch("CREATE TABLE values_table(value INTEGER)")
        .unwrap();
    drop(connection);

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    reserve(&file).unwrap();
    child(&path, "native");
    drop(file);

    let connection = native(&path);
    connection.execute_batch("BEGIN IMMEDIATE").unwrap();
    child(&path, "ofd");
    // Closing the other process's descriptor must not release our writer.
    child(&path, "native");
    connection.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn simultaneous_database_creators_preserve_all_rows() {
    const CHILD_ROOT: &str = "CRAB_TEST_SQLITE_CREATOR_ROOT";
    const CHILD_ID: &str = "CRAB_TEST_SQLITE_CREATOR_ID";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let root = std::path::PathBuf::from(root);
        let path = root.join("database.sqlite");
        let id: u32 = std::env::var(CHILD_ID).unwrap().parse().unwrap();
        let connection =
            open_database(&root, &path, DatabaseMode::Create, Duration::from_secs(2)).unwrap();
        connection
            .execute_batch("CREATE TABLE IF NOT EXISTS creators(id INTEGER PRIMARY KEY)")
            .unwrap();
        connection
            .execute("INSERT INTO creators VALUES (?1)", [id])
            .unwrap();
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let children: Vec<_> = (0..8).map(|id| {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "private_fs::platform::database::tests::simultaneous_database_creators_preserve_all_rows"])
            .env_clear()
            .env(CHILD_ROOT, &root)
            .env(CHILD_ID, id.to_string())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn().unwrap()
    }).collect();
    for child in children {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let connection = open_database(
        &root,
        &root.join("database.sqlite"),
        DatabaseMode::ReadOnly,
        Duration::ZERO,
    )
    .unwrap();
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM creators", [], |row| row
                .get::<_, u32>(0))
            .unwrap(),
        8
    );
}

#[test]
fn unsafe_database_entries_are_rejected_without_mutation() {
    for suffix in ["", "-journal", "-wal", "-shm", "-owner"] {
        for unsafe_kind in ["symlink", "hardlink", "public"] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("cache");
            let path = root.join("database.sqlite");
            Directory::root(&root, true).unwrap();
            let entry = root.join(format!("database.sqlite{suffix}"));
            let sentinel = tmp.path().join("sentinel");
            std::fs::write(&sentinel, b"do not modify").unwrap();
            std::fs::set_permissions(&sentinel, std::fs::Permissions::from_mode(0o600)).unwrap();
            match unsafe_kind {
                "symlink" => symlink(&sentinel, &entry).unwrap(),
                "hardlink" => std::fs::hard_link(&sentinel, &entry).unwrap(),
                "public" => {
                    std::fs::write(&entry, b"do not modify").unwrap();
                    std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o644))
                        .unwrap();
                }
                _ => unreachable!(),
            }
            let before = std::fs::symlink_metadata(&entry)
                .unwrap()
                .permissions()
                .mode();
            for mode in [
                DatabaseMode::Create,
                DatabaseMode::ReadWrite,
                DatabaseMode::ReadOnly,
            ] {
                assert!(
                    matches!(
                        open_database(&root, &path, mode, Duration::ZERO),
                        Err(CacheError::UnsafeRoot { .. })
                    ),
                    "{suffix} {unsafe_kind}"
                );
                assert_eq!(std::fs::read(&sentinel).unwrap(), b"do not modify");
                assert_eq!(
                    std::fs::symlink_metadata(&entry)
                        .unwrap()
                        .permissions()
                        .mode(),
                    before
                );
                if !suffix.is_empty() {
                    assert!(!path.exists());
                }
            }
        }
    }
}

#[test]
fn database_open_validates_the_entire_cache_owned_path() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let path = root.join("index/database.sqlite");
    Directory::root(&root.join("index"), true).unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let alias = tmp.path().join("alias");
    symlink(&root, &alias).unwrap();
    for (selected_root, selected_path) in [
        (alias.clone(), alias.join("index/database.sqlite")),
        (root.clone(), root.join("../outside/database.sqlite")),
    ] {
        assert!(
            open_database(
                &selected_root,
                &selected_path,
                DatabaseMode::Create,
                Duration::ZERO
            )
            .is_err()
        );
    }
    symlink(&outside, root.join("linked-index")).unwrap();
    assert!(
        open_database(
            &root,
            &root.join("linked-index/database.sqlite"),
            DatabaseMode::Create,
            Duration::ZERO
        )
        .is_err()
    );
    for directory in [&root, &root.join("index")] {
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(
            open_database(&root, &path, DatabaseMode::Create, Duration::ZERO),
            Err(CacheError::UnsafeRoot { .. })
        ));
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert!(!outside.join("database.sqlite").exists());
    assert!(!path.exists());
}

#[test]
fn fresh_database_and_sqlite_side_files_are_private_without_chmod() {
    const CHILD: &str = "CRAB_TEST_PRIVATE_SQLITE_UMASK";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "private_fs::platform::database::tests::fresh_database_and_sqlite_side_files_are_private_without_chmod"])
            .env(CHILD, "1")
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    // SAFETY: this is an isolated child test process, running only this
    // synchronous test; changing umask cannot affect other test fixtures.
    unsafe {
        libc::umask(0);
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let path = root.join("database.sqlite");
    let connection = open_database(&root, &path, DatabaseMode::Create, Duration::ZERO).unwrap();
    connection.execute_batch("CREATE TABLE values_table(value INTEGER); BEGIN IMMEDIATE; INSERT INTO values_table VALUES (1);").unwrap();
    for path in [
        &path,
        &root.join("database.sqlite-journal"),
        &root.join("database.sqlite-owner"),
    ] {
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    connection
        .execute_batch("COMMIT; PRAGMA journal_mode=WAL; INSERT INTO values_table VALUES (2);")
        .unwrap();
    for path in [
        &path,
        &root.join("database.sqlite-wal"),
        &root.join("database.sqlite-shm"),
    ] {
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert_eq!(
        std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    // Reopening must not replace the existing inode or truncate the table.
    drop(open_database(&root, &path, DatabaseMode::Create, Duration::ZERO).unwrap());
    assert_eq!(
        connection
            .query_row("SELECT SUM(value) FROM values_table", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        3
    );
    let missing = root.join("absent.sqlite");
    for mode in [DatabaseMode::ReadOnly, DatabaseMode::ReadWrite] {
        assert!(open_database(&root, &missing, mode, Duration::ZERO).is_err());
        assert!(!missing.exists());
    }
}
