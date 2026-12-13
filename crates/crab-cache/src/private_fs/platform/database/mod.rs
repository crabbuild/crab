use rusqlite::{Connection, OpenFlags};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{Directory, OsStr, Path, component_name, io, unsafe_path, validate_permissions};
use crate::private_fs::DatabaseMode;
use crate::{CacheError, Result};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod file;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod generation;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(in crate::private_fs) use generation::Generation;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod lifetime_tests;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod locking;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod shm;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod vfs;

pub(crate) struct Database {
    connection: std::mem::ManuallyDrop<Connection>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    registration: std::mem::ManuallyDrop<vfs::Registration>,
}

impl std::ops::Deref for Database {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.connection
    }
}

impl Database {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(in crate::private_fs) fn generation(&self) -> Arc<Generation> {
        self.registration.generation()
    }

    // Do not expose &mut Connection: replacing it could let the old SQLite
    // handle outlive its registered callbacks. Transactions borrow the owner.
    #[cfg(feature = "local-cache")]
    pub(crate) fn transaction(&mut self) -> rusqlite::Result<rusqlite::Transaction<'_>> {
        self.connection.transaction()
    }

    pub(crate) fn transaction_with_behavior(
        &mut self,
        behavior: rusqlite::TransactionBehavior,
    ) -> rusqlite::Result<rusqlite::Transaction<'_>> {
        self.connection.transaction_with_behavior(behavior)
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        // SAFETY: Drop runs once; ManuallyDrop prevents a second close. Keep
        // VFS callback storage live until SQLite confirms all handles closed.
        let connection = unsafe { std::mem::ManuallyDrop::take(&mut self.connection) };
        if let Err((connection, error)) = connection.close() {
            // A forgotten SQLite statement can make close return BUSY. Leaking
            // both owners in that programming-error case prevents dangling C
            // callback pointers; normal borrowed statements cannot outlive us.
            tracing::error!(%error, "private cache database still has outstanding SQLite handles");
            std::mem::forget(connection);
            return;
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        // SAFETY: SQLite has closed every file using this registration.
        unsafe {
            std::mem::ManuallyDrop::drop(&mut self.registration);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg(any(feature = "local-cache", test))]
pub(in crate::private_fs) fn open_database(
    root: &Path,
    path: &Path,
    mode: DatabaseMode,
    busy_timeout: Duration,
) -> Result<Database> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| unsafe_path(path, "entry is outside cache root"))?;
    let root = Directory::root(root, mode == DatabaseMode::Create)?;
    open_database_at(&root, relative, mode, busy_timeout)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(in crate::private_fs) fn open_database_at(
    root: &Directory,
    relative: &Path,
    mode: DatabaseMode,
    busy_timeout: Duration,
) -> Result<Database> {
    open_with_generation(root, relative, mode, busy_timeout, None)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(in crate::private_fs) fn open_database_leased(
    root: &Directory,
    relative: &Path,
    expected: &Generation,
    busy_timeout: Duration,
) -> Result<Database> {
    open_with_generation(
        root,
        relative,
        DatabaseMode::ReadWrite,
        busy_timeout,
        Some(expected),
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(in crate::private_fs) fn validate_database_generation(
    root: &Directory,
    relative: &Path,
    expected: &Generation,
) -> Result<()> {
    let (directory, name) = root.descendant_parent(relative, false)?;
    expected
        .validate(&directory, &name)
        .map_err(|code| CacheError::Index {
            path: root.path.join(relative).display().to_string(),
            source: rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None),
        })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_with_generation(
    root: &Directory,
    relative: &Path,
    mode: DatabaseMode,
    busy_timeout: Duration,
    expected: Option<&Generation>,
) -> Result<Database> {
    let (directory, name) = root.descendant_parent(relative, mode == DatabaseMode::Create)?;
    let path = root.path.join(relative);
    let path = path.as_path();
    // All in-process cache database connections must use this owner. Native
    // POSIX SQLite locks can be lost by closing an unrelated fd for that inode;
    // native SQLite interoperability is supported only across processes.
    let started = Instant::now();
    let _mutation = loop {
        match directory.mutation() {
            Ok(guard) => break guard,
            Err(CacheError::Io(error))
                if error.kind() == io::ErrorKind::WouldBlock
                    && started.elapsed() < busy_timeout =>
            {
                let remaining = busy_timeout.saturating_sub(started.elapsed());
                std::thread::sleep(Duration::from_millis(5).min(remaining));
            }
            Err(error) => return Err(error),
        }
    };
    if let Some(expected) = expected {
        expected
            .validate(&directory, &name)
            .map_err(|code| CacheError::Index {
                path: path.display().to_string(),
                source: rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None),
            })?;
    }
    let filename = path
        .file_name()
        .ok_or_else(|| unsafe_path(path, "database has no filename"))?;
    let mut recovery_files = false;
    for suffix in ["-journal", "-wal", "-shm", "-owner"] {
        let mut side_name = filename.to_os_string();
        side_name.push(suffix);
        let exists = validate_file(&directory, &side_name)?;
        recovery_files |= exists && suffix != "-owner";
    }
    if !validate_file(&directory, filename)? {
        if recovery_files {
            return Err(unsafe_path(
                path,
                "missing database has recovery side files",
            ));
        }
        if mode != DatabaseMode::Create {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        // Exclusive creation cannot touch an existing SQLite inode. The fd is
        // closed before SQLite opens, and no later pathname chmod is needed.
        drop(directory.open_component(&name, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL, path)?);
        directory.file.sync_all()?;
    }
    // Reopening needs independent file descriptions for SQLite's OFD locks.
    // Retain the old lease for identity, never reuse its main fd for a new connection.
    let generation = Arc::new(Generation::open(&directory, &name, mode)?);
    if let Some(expected) = expected
        && !generation.matches(expected)?
    {
        return Err(unsafe_path(
            path,
            "database generation changed while reopening",
        ));
    }
    drop(_mutation);
    let registration = vfs::Registration::new(directory, name, generation, busy_timeout, mode)?;
    let flags = if mode == DatabaseMode::ReadOnly {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    // SQLite sees only a private virtual name. Every subsequent side-file
    // operation uses the registration's retained directory descriptor.
    let connection =
        Connection::open_with_flags_and_vfs(vfs::VIRTUAL_DATABASE, flags, registration.name()?)
            .map_err(|source| CacheError::Index {
                path: path.display().to_string(),
                source,
            })?;
    connection
        .busy_timeout(busy_timeout)
        .map_err(|source| CacheError::Index {
            path: path.display().to_string(),
            source,
        })?;
    if mode == DatabaseMode::ReadOnly {
        // SQLite's exclusive pager uses a heap WAL index under the real main
        // file lock. Disable close-time checkpointing as well as SQL writes;
        // inspecting recovery state must never repair or remove it.
        connection
            .set_db_config(
                rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                true,
            )
            .and_then(|_| {
                connection
                    .execute_batch("PRAGMA locking_mode = EXCLUSIVE; PRAGMA temp_store = MEMORY;")
            })
            .map_err(|source| CacheError::Index {
                path: path.display().to_string(),
                source,
            })?;
    }
    Ok(Database {
        connection: std::mem::ManuallyDrop::new(connection),
        registration: std::mem::ManuallyDrop::new(registration),
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[cfg(any(feature = "local-cache", test))]
pub(in crate::private_fs) fn open_database(
    _root: &Path,
    path: &Path,
    _mode: DatabaseMode,
    _busy_timeout: Duration,
) -> Result<Database> {
    Err(unsafe_path(
        path,
        "private SQLite locking is unavailable on this platform",
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(in crate::private_fs) fn open_database_at(
    _root: &Directory,
    relative: &Path,
    _mode: DatabaseMode,
    _busy_timeout: Duration,
) -> Result<Database> {
    Err(unsafe_path(
        relative,
        "private SQLite locking is unavailable on this platform",
    ))
}

fn validate_file(directory: &Directory, name: &OsStr) -> Result<bool> {
    let path = directory.path.join(name);
    let name = component_name(name)?;
    let stat = match directory.stat_component(&name) {
        Ok(stat) => stat,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    validate_permissions(stat.st_mode, stat.st_uid, &path)?;
    if stat.st_mode & libc::S_IFMT != libc::S_IFREG || stat.st_nlink > 1 {
        return Err(unsafe_path(
            &path,
            &format!(
                "database entry is a special file or has another hard link (mode={:o}, links={})",
                stat.st_mode, stat.st_nlink
            ),
        ));
    }
    // macOS can report a regular journal with zero links when another SQLite
    // connection unlinks it during fstatat. This is disappearance, not a hard
    // link or permission failure; SQLite owns subsequent journal resolution.
    Ok(stat.st_nlink == 1)
}

#[cfg(test)]
mod tests;
