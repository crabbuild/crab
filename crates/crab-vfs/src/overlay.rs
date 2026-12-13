//! Copy-on-write overlay store backed by SQLite.
//!
//! Tracks local modifications (creates, modifies, deletes, renames,
//! mkdirs) in a SQLite database at `.crab/overlay.db` with file
//! content stored on disk at `.crab/overlay/upper/`. Mirrors
//! artifact-fs's `overlay.Store` pattern.
//!
//! The store implements both [`OverlayLookup`] (read side, used by the
//! resolver) and [`OverlayWriter`] (write side, used by the engine).

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use fs4::fs_std::FileExt as LockFileExt;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use tracing::{debug, trace, warn};

use crate::core::error::{CrabError, Result};
use crate::engine::{BaseRenameEntry, OverlayWriter};
use crate::resolver::{OverlayEntry, OverlayKind, OverlayLookup};
use crate::snapshot::NodeType;

// ---------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------

const MIGRATIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS overlay_entries (
        path TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        backing_path TEXT,
        mode INTEGER NOT NULL,
        size_bytes INTEGER NOT NULL DEFAULT 0,
        mtime_unix_ns INTEGER NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_overlay_kind ON overlay_entries(kind)",
];

// ---------------------------------------------------------------------------
// OverlayStore
// ---------------------------------------------------------------------------

/// SQLite-backed copy-on-write overlay store.
///
/// Thread safety: SQLite metadata access is serialized, while independent
/// backing-file mutations share a publish lease and may run concurrently.
pub struct OverlayStore {
    db: Mutex<Connection>,
    publish_lock: RwLock<()>,
    upper_dir: PathBuf,
}

/// Persisted overlay mutation with backing-file information.
#[derive(Debug, Clone)]
pub struct OverlayRecord {
    pub path: String,
    pub kind: OverlayKind,
    pub backing_path: Option<PathBuf>,
    pub base_path: Option<String>,
    pub mode: u32,
    pub size: u64,
    pub mtime_ns: i64,
}

impl OverlayStore {
    /// Open or create an overlay store.
    ///
    /// - `db_path`: path to the SQLite database (e.g. `.crab/overlay.db`)
    /// - `upper_dir`: directory for backing files (e.g. `.crab/overlay/upper/`)
    pub fn open(db_path: &Path, upper_dir: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::create_dir_all(upper_dir)?;

        let conn = Connection::open(db_path).map_err(map_sqlite_err)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
            .map_err(map_sqlite_err)?;

        for migration in MIGRATIONS {
            conn.execute_batch(migration).map_err(map_sqlite_err)?;
        }

        // Migrate columns added after the original overlay schema.
        Self::migrate_add_columns(&conn)?;

        let store = Self {
            db: Mutex::new(conn),
            publish_lock: RwLock::new(()),
            upper_dir: upper_dir.to_path_buf(),
        };

        debug!(db = %db_path.display(), upper = %upper_dir.display(), "overlay store opened");

        Ok(store)
    }

    /// Open or create an overlay store and remove unreferenced backing files.
    ///
    /// Use only before a mount starts serving FUSE requests. Live inspection,
    /// export, commit, and reset paths must not delete upper files that may be
    /// waiting on delayed metadata writes from the kernel.
    pub fn open_with_orphan_cleanup(db_path: &Path, upper_dir: &Path) -> Result<Self> {
        let store = Self::open(db_path, upper_dir)?;
        store.cleanup_orphaned_backing_files()?;
        Ok(store)
    }

    /// Add `source_oid` and `target_path` columns if they don't exist.
    ///
    /// Uses `PRAGMA table_info` to check column presence before running
    /// `ALTER TABLE`. SQLite `ADD COLUMN` with a default is safe on
    /// existing data.
    fn migrate_add_columns(conn: &Connection) -> Result<()> {
        let mut has_source_oid = false;
        let mut has_target_path = false;
        let mut has_base_path = false;

        let mut stmt = conn
            .prepare("PRAGMA table_info(overlay_entries)")
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(map_sqlite_err)?;
        for col in rows {
            let name = col.map_err(map_sqlite_err)?;
            if name == "source_oid" {
                has_source_oid = true;
            } else if name == "target_path" {
                has_target_path = true;
            } else if name == "base_path" {
                has_base_path = true;
            }
        }
        drop(stmt);

        if !has_source_oid {
            conn.execute_batch("ALTER TABLE overlay_entries ADD COLUMN source_oid TEXT DEFAULT ''")
                .map_err(map_sqlite_err)?;
            debug!("migrated overlay schema: added source_oid column");
        }
        if !has_target_path {
            conn.execute_batch(
                "ALTER TABLE overlay_entries ADD COLUMN target_path TEXT DEFAULT ''",
            )
            .map_err(map_sqlite_err)?;
            debug!("migrated overlay schema: added target_path column");
        }
        if !has_base_path {
            conn.execute_batch("ALTER TABLE overlay_entries ADD COLUMN base_path TEXT DEFAULT ''")
                .map_err(map_sqlite_err)?;
            debug!("migrated overlay schema: added base_path column");
        }

        Ok(())
    }

    /// Delete orphaned backing files in `upper/` not referenced by any
    /// overlay entry. This handles crash recovery where the DB was
    /// committed but backing files were left behind, or vice versa.
    fn cleanup_orphaned_backing_files(&self) -> Result<()> {
        let db = self.db.lock().map_err(|_| lock_poisoned())?;

        // Collect all referenced backing paths from the DB.
        let mut stmt = db
            .prepare("SELECT backing_path FROM overlay_entries WHERE backing_path IS NOT NULL")
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(map_sqlite_err)?;

        let mut referenced: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        for row in rows {
            let path_str = row.map_err(map_sqlite_err)?;
            referenced.insert(PathBuf::from(path_str));
        }
        drop(stmt);
        drop(db);

        // Walk upper_dir and delete unreferenced files.
        let mut orphan_count = 0u64;
        if let Ok(walker) = walk_dir_files(&self.upper_dir) {
            for file_path in walker {
                if !referenced.contains(&file_path) {
                    warn!(path = %file_path.display(), "deleting orphaned backing file");
                    let _ = std::fs::remove_file(&file_path);
                    orphan_count += 1;
                }
            }
        }

        if orphan_count > 0 {
            warn!(count = orphan_count, "cleaned up orphaned backing files");
        }

        Ok(())
    }

    /// Delete the overlay database and upper directory, providing a fresh start.
    ///
    /// Call this before `OverlayStore::open` to discard all local modifications.
    pub fn clean(db_path: &Path, upper_dir: &Path) -> Result<()> {
        if db_path.exists() {
            std::fs::remove_file(db_path)?;
            // Also remove WAL and SHM files if present.
            let wal = db_path.with_extension("db-wal");
            let shm = db_path.with_extension("db-shm");
            let _ = std::fs::remove_file(wal);
            let _ = std::fs::remove_file(shm);
            debug!(path = %db_path.display(), "deleted overlay database");
        }
        if upper_dir.exists() {
            std::fs::remove_dir_all(upper_dir)?;
            debug!(path = %upper_dir.display(), "deleted overlay upper directory");
        }
        Ok(())
    }

    /// Remove all overlay entries and backing files without replacing the DB.
    ///
    /// This keeps other open SQLite connections attached to the same overlay
    /// database, which live FUSE mounts rely on when a CLI reset runs out of
    /// process.
    pub fn clear(&self) -> Result<()> {
        // FUSE can still deliver delayed metadata writes while a live reset is
        // draining. A second pass removes rows or files that appeared between
        // the first DB clear and upper-directory sweep.
        self.clear_entries()?;
        clear_directory_contents(&self.upper_dir)?;
        self.clear_entries()?;
        clear_directory_contents(&self.upper_dir)?;
        debug!(path = %self.upper_dir.display(), "cleared overlay store");
        Ok(())
    }

    /// Retire selected rows and backing files while the caller holds the publish freeze.
    pub(crate) fn clear_paths(&self, paths: &std::collections::HashSet<String>) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let retired = self
            .records()?
            .into_iter()
            .filter(|record| paths.contains(&record.path))
            .collect::<Vec<_>>();
        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        let tx = db.unchecked_transaction()?;
        {
            let mut delete = tx.prepare("DELETE FROM overlay_entries WHERE path = ?1")?;
            for record in &retired {
                delete.execute(params![record.path])?;
            }
        }
        let mut backing = Vec::new();
        for record in retired {
            if let Some(path) = record.backing_path {
                let referenced: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM overlay_entries WHERE backing_path = ?1)",
                    params![path.to_string_lossy()],
                    |row| row.get(0),
                )?;
                if !referenced {
                    backing.push(path);
                }
            }
        }
        tx.commit()?;
        checkpoint_wal(&db)?;
        drop(db);
        backing.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
        for path in backing {
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            let result = if metadata.is_dir() && !metadata.file_type().is_symlink() {
                // A retired directory may still contain retained children. Never
                // recursively sweep it: their rows and bytes remain authoritative.
                std::fs::remove_dir(&path)
            } else {
                std::fs::remove_file(&path)
            };
            match result {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn clear_entries(&self) -> Result<()> {
        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        db.execute("DELETE FROM overlay_entries", [])
            .map_err(map_sqlite_err)?;
        checkpoint_wal(&db)?;
        Ok(())
    }

    /// Flush pending WAL frames so out-of-process readers see current rows.
    pub fn checkpoint_wal(&self) -> Result<()> {
        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        checkpoint_wal(&db)
    }

    /// Number of unpublished overlay changes, including delete markers.
    pub fn dirty_count(&self) -> Result<i64> {
        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM overlay_entries", [], |row| row.get(0))
            .map_err(map_sqlite_err)?;
        Ok(count)
    }

    /// Paths of unpublished overlay changes, including delete markers, sorted.
    pub fn dirty_paths(&self) -> Result<Vec<String>> {
        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        let mut stmt = db
            .prepare("SELECT path FROM overlay_entries ORDER BY path")
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map([], |row| row.get(0))
            .map_err(map_sqlite_err)?;
        let mut paths = Vec::new();
        for row in rows {
            paths.push(row.map_err(map_sqlite_err)?);
        }
        Ok(paths)
    }

    /// Read dirty overlay state from an existing database without creating or migrating it.
    pub fn read_dirty_state(db_path: &Path, include_paths: bool) -> Result<(i64, Vec<String>)> {
        if !db_path.exists() {
            return Ok((0, Vec::new()));
        }

        let db = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(map_sqlite_err)?;
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM overlay_entries", [], |row| row.get(0))
            .map_err(map_sqlite_err)?;
        if !include_paths || count == 0 {
            return Ok((count, Vec::new()));
        }

        let mut stmt = db
            .prepare("SELECT path FROM overlay_entries ORDER BY path")
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map([], |row| row.get(0))
            .map_err(map_sqlite_err)?;
        let mut paths = Vec::new();
        for row in rows {
            paths.push(row.map_err(map_sqlite_err)?);
        }
        Ok((count, paths))
    }

    /// Return all overlay mutations, including deletion markers, sorted by path.
    pub fn records(&self) -> Result<Vec<OverlayRecord>> {
        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        let mut stmt = db
            .prepare(
                "SELECT path, kind, backing_path, base_path, mode, size_bytes, mtime_unix_ns
                 FROM overlay_entries ORDER BY path",
            )
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map([], |row| {
                let kind: String = row.get(1)?;
                Ok(OverlayRecord {
                    path: row.get(0)?,
                    kind: parse_overlay_kind(&kind),
                    backing_path: row.get::<_, Option<String>>(2)?.map(PathBuf::from),
                    base_path: non_empty_string(row.get(3)?),
                    mode: row.get::<_, i64>(4)? as u32,
                    size: row.get::<_, i64>(5)? as u64,
                    mtime_ns: row.get(6)?,
                })
            })
            .map_err(map_sqlite_err)?;

        let mut records = Vec::new();
        for row in rows {
            records.push(row.map_err(map_sqlite_err)?);
        }
        Ok(records)
    }

    /// Freeze writes to this overlay until the returned guard is dropped.
    ///
    /// The exclusive lease spans processes and waits for mutations that
    /// already hold shared leases to finish.
    pub fn freeze_writes(&self) -> Result<OverlayFreezeGuard<'_>> {
        let guard = self.publish_lock.write().map_err(|_| lock_poisoned())?;
        let lock_file = self.open_publish_lock()?;
        LockFileExt::lock_exclusive(&lock_file).map_err(CrabError::Io)?;
        Ok(OverlayFreezeGuard {
            _lock_file: lock_file,
            _guard: guard,
        })
    }

    /// Reconcile the overlay against a new base snapshot.
    ///
    /// For each overlay entry, calls `base_lookup(path)` to check whether
    /// lineage-backed entries still apply to the current base. Stale entries
    /// are removed:
    ///
    /// - `delete` where base no longer has the path → remove (irrelevant)
    /// - `create`/`mkdir`/`symlink` → keep; these are local-only edits
    /// - `modify`/`rename`: compare `source_oid` against new base `object_oid`:
    ///   - no source lineage → KEEP
    ///   - base exists AND `source_oid` matches base `object_oid` → KEEP
    ///   - base exists AND `source_oid` differs → REMOVE (stale)
    ///   - base gone → REMOVE
    ///
    /// This mirrors artifact-fs's OID-aware reconciliation logic.
    pub fn reconcile<F>(&self, base_lookup: F) -> Result<()>
    where
        F: Fn(&str) -> Option<ReconcileBaseInfo>,
    {
        let db = self.db.lock().map_err(|_| lock_poisoned())?;

        // Read all overlay entries including source_oid.
        let mut stmt = db
            .prepare(
                "SELECT path, kind, mtime_unix_ns, source_oid, base_path \
                 FROM overlay_entries ORDER BY path",
            )
            .map_err(map_sqlite_err)?;

        let entries: Vec<(String, String, i64, String, String)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .map_err(map_sqlite_err)?
            .filter_map(std::result::Result::ok)
            .collect();

        drop(stmt);

        let mut to_remove: Vec<(String, String, i64, String)> = Vec::new();

        for (path, kind, mtime_ns, source_oid, base_path) in &entries {
            let lookup_path = if base_path.is_empty() {
                path.as_str()
            } else {
                base_path.as_str()
            };
            let base = base_lookup(lookup_path);
            let should_remove = match kind.as_str() {
                "delete" => base.is_none(),
                "create" | "mkdir" | "symlink" => false,
                "modify" | "rename" => {
                    if source_oid.is_empty() && base_path.is_empty() {
                        false
                    } else {
                        match &base {
                            Some(b) => {
                                // Base exists — keep only if source_oid matches.
                                let base_oid = b.object_oid.as_deref().unwrap_or("");
                                source_oid != base_oid
                            }
                            None => true, // Base gone — stale.
                        }
                    }
                }
                _ => false,
            };
            if should_remove {
                to_remove.push((path.clone(), kind.clone(), *mtime_ns, source_oid.clone()));
            }
        }

        if to_remove.is_empty() {
            debug!("reconcile: no stale overlay entries");
            return Ok(());
        }

        // Delete stale entries in a transaction, guarded by source_oid and
        // mtime to avoid racing with concurrent FUSE writes.
        let tx = db.unchecked_transaction().map_err(map_sqlite_err)?;
        {
            let mut del_stmt = tx
                .prepare(
                    "DELETE FROM overlay_entries \
                     WHERE path = ? AND kind = ? AND source_oid = ? AND mtime_unix_ns = ?",
                )
                .map_err(map_sqlite_err)?;

            for (path, kind, mtime_ns, source_oid) in &to_remove {
                del_stmt
                    .execute(params![path, kind, source_oid, mtime_ns])
                    .map_err(map_sqlite_err)?;
            }
        }
        tx.commit().map_err(map_sqlite_err)?;

        // Delete backing files after commit (reverse order so children
        // are removed before parents).
        for (path, _kind, _mtime, _oid) in to_remove.iter().rev() {
            let backing = self.backing_path(path);
            if backing.exists() {
                let _ = std::fs::remove_file(&backing);
            }
        }

        debug!(removed = to_remove.len(), "reconcile complete");
        Ok(())
    }

    // --- Internal helpers ---

    /// Compute the on-disk backing path for a given overlay path.
    fn backing_path(&self, path: &str) -> PathBuf {
        self.upper_dir.join(clean_path(path))
    }

    fn publish_lock_path(&self) -> PathBuf {
        self.upper_dir.parent().map_or_else(
            || self.upper_dir.join("publish.lock"),
            |parent| parent.join("publish.lock"),
        )
    }

    fn open_publish_lock(&self) -> Result<File> {
        let path = self.publish_lock_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .map_err(CrabError::Io)
    }

    fn begin_write(&self) -> Result<OverlayWriteGuard<'_>> {
        let guard = match self.publish_lock.try_read() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err(CrabError::Forbidden {
                    path: "overlay writes are frozen during publish".into(),
                });
            }
            Err(std::sync::TryLockError::Poisoned(_)) => return Err(lock_poisoned()),
        };
        let lock_file = self.open_publish_lock()?;
        if !LockFileExt::try_lock_shared(&lock_file).map_err(CrabError::Io)? {
            return Err(CrabError::Forbidden {
                path: "overlay writes are frozen during publish".into(),
            });
        }
        Ok(OverlayWriteGuard {
            _lock_file: lock_file,
            _guard: guard,
        })
    }

    /// Current time in nanoseconds since epoch.
    fn now_ns() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as i64)
    }

    fn record_content_change(
        conn: &Connection,
        path: &str,
        size: u64,
        mtime_ns: i64,
    ) -> Result<()> {
        // A promoted copy may be discarded when its base changes. Once content
        // is edited, the overlay owns it; retaining base lineage would let
        // refresh silently remove unpublished bytes.
        conn.execute(
            "UPDATE overlay_entries SET size_bytes = ?1, mtime_unix_ns = ?2,
             kind = CASE WHEN kind = 'create' THEN 'create' ELSE 'modify' END,
             source_oid = '', base_path = '' WHERE path = ?3",
            params![size as i64, mtime_ns, path],
        )
        .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Upsert an overlay entry into the database.
    fn upsert_entry(
        conn: &Connection,
        path: &str,
        kind: &str,
        backing_path: Option<&str>,
        mode: u32,
        size: u64,
        mtime_ns: i64,
        lineage: EntryLineage<'_>,
    ) -> Result<()> {
        conn.execute(
            "INSERT INTO overlay_entries(path, kind, backing_path, mode, size_bytes, mtime_unix_ns, source_oid, base_path)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(path) DO UPDATE SET
               kind = excluded.kind,
               backing_path = excluded.backing_path,
               mode = excluded.mode,
               size_bytes = excluded.size_bytes,
               mtime_unix_ns = excluded.mtime_unix_ns,
               source_oid = excluded.source_oid,
               base_path = excluded.base_path",
            params![
                path,
                kind,
                backing_path,
                mode,
                size as i64,
                mtime_ns,
                lineage.source_oid,
                lineage.base_path
            ],
        )
        .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Read a single overlay entry from the database.
    fn query_entry(conn: &Connection, path: &str) -> Result<Option<OverlayEntry>> {
        let result = conn
            .query_row(
                "SELECT path, kind, backing_path, mode, size_bytes, mtime_unix_ns
                 FROM overlay_entries WHERE path = ?1",
                params![path],
                |row| {
                    Ok(RawEntry {
                        path: row.get(0)?,
                        kind: row.get(1)?,
                        backing_path: row.get(2)?,
                        mode: row.get::<_, i64>(3)? as u32,
                        size: row.get::<_, i64>(4)? as u64,
                        mtime_ns: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(map_sqlite_err)?;

        Ok(result.map(RawEntry::into_overlay_entry))
    }

    /// List overlay entries whose paths match `prefix/%`.
    fn query_by_prefix(conn: &Connection, prefix: &str) -> Result<Vec<OverlayEntry>> {
        let pattern = if prefix.is_empty() {
            "%".to_owned()
        } else {
            format!("{prefix}/%")
        };

        let mut stmt = conn
            .prepare(
                "SELECT path, kind, backing_path, mode, size_bytes, mtime_unix_ns
                 FROM overlay_entries WHERE path LIKE ?1 ORDER BY path",
            )
            .map_err(map_sqlite_err)?;

        let rows = stmt
            .query_map(params![pattern], |row| {
                Ok(RawEntry {
                    path: row.get(0)?,
                    kind: row.get(1)?,
                    backing_path: row.get(2)?,
                    mode: row.get::<_, i64>(3)? as u32,
                    size: row.get::<_, i64>(4)? as u64,
                    mtime_ns: row.get(5)?,
                })
            })
            .map_err(map_sqlite_err)?;

        let mut entries = Vec::new();
        for row in rows {
            let raw = row.map_err(map_sqlite_err)?;
            entries.push(raw.into_overlay_entry());
        }
        Ok(entries)
    }

    fn query_children_page(
        conn: &Connection,
        parent_path: &str,
        after_name: Option<&str>,
        limit: usize,
    ) -> Result<Vec<OverlayEntry>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let prefix = if parent_path.is_empty() {
            String::new()
        } else {
            format!("{parent_path}/")
        };
        let after_path = format!("{prefix}{}", after_name.unwrap_or(""));
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut entries = Vec::new();

        if prefix.is_empty() {
            let mut stmt = conn
                .prepare(
                    "SELECT path, kind, backing_path, mode, size_bytes, mtime_unix_ns
                     FROM overlay_entries
                     WHERE path > ?1 AND instr(path, '/') = 0
                     ORDER BY path LIMIT ?2",
                )
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map(params![after_path, limit], raw_entry_from_row)
                .map_err(map_sqlite_err)?;
            for row in rows {
                entries.push(row.map_err(map_sqlite_err)?.into_overlay_entry());
            }
        } else {
            let upper = format!("{prefix}\u{10ffff}");
            let child_start = i64::try_from(prefix.len() + 1).unwrap_or(i64::MAX);
            let mut stmt = conn
                .prepare(
                    "SELECT path, kind, backing_path, mode, size_bytes, mtime_unix_ns
                     FROM overlay_entries
                     WHERE path > ?1 AND path < ?2
                       AND instr(substr(path, ?3), '/') = 0
                     ORDER BY path LIMIT ?4",
                )
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map(
                    params![after_path, upper, child_start, limit],
                    raw_entry_from_row,
                )
                .map_err(map_sqlite_err)?;
            for row in rows {
                entries.push(row.map_err(map_sqlite_err)?.into_overlay_entry());
            }
        }
        Ok(entries)
    }

    fn query_rename_row(conn: &Connection, path: &str) -> Result<Option<RenameRow>> {
        conn.query_row(
            "SELECT path, kind, backing_path, mode, size_bytes, mtime_unix_ns, source_oid, base_path
             FROM overlay_entries WHERE path = ?1",
            params![path],
            |row| {
                Ok(RenameRow {
                    path: row.get(0)?,
                    kind: row.get(1)?,
                    backing_path: row.get(2)?,
                    mode: row.get::<_, i64>(3)? as u32,
                    size: row.get::<_, i64>(4)? as u64,
                    mtime_ns: row.get(5)?,
                    source_oid: row.get(6)?,
                    base_path: row.get(7)?,
                })
            },
        )
        .optional()
        .map_err(map_sqlite_err)
    }

    fn query_descendant_rename_rows(conn: &Connection, path: &str) -> Result<Vec<RenameRow>> {
        let prefix = format!("{path}/");
        let mut stmt = conn
            .prepare(
                "SELECT path, kind, backing_path, mode, size_bytes, mtime_unix_ns, source_oid, base_path
                 FROM overlay_entries ORDER BY path",
            )
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(RenameRow {
                    path: row.get(0)?,
                    kind: row.get(1)?,
                    backing_path: row.get(2)?,
                    mode: row.get::<_, i64>(3)? as u32,
                    size: row.get::<_, i64>(4)? as u64,
                    mtime_ns: row.get(5)?,
                    source_oid: row.get(6)?,
                    base_path: row.get(7)?,
                })
            })
            .map_err(map_sqlite_err)?;

        let mut descendants = Vec::new();
        for row in rows {
            let row = row.map_err(map_sqlite_err)?;
            if row.path.starts_with(&prefix) {
                descendants.push(row);
            }
        }
        Ok(descendants)
    }

    fn query_base_path(conn: &Connection, path: &str) -> Result<Option<String>> {
        conn.query_row(
            "SELECT base_path FROM overlay_entries WHERE path = ?1",
            params![path],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(map_sqlite_err)
        .map(|value| value.and_then(non_empty_string))
    }
}

fn raw_entry_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawEntry> {
    Ok(RawEntry {
        path: row.get(0)?,
        kind: row.get(1)?,
        backing_path: row.get(2)?,
        mode: row.get::<_, i64>(3)? as u32,
        size: row.get::<_, i64>(4)? as u64,
        mtime_ns: row.get(5)?,
    })
}

struct OverlayWriteGuard<'a> {
    _lock_file: File,
    _guard: std::sync::RwLockReadGuard<'a, ()>,
}

impl Drop for OverlayWriteGuard<'_> {
    fn drop(&mut self) {
        // A forked child can retain the open file description until exec.
        // End the lease before releasing the in-process guard, even then.
        if let Err(error) = LockFileExt::unlock(&self._lock_file) {
            tracing::warn!(%error, "overlay write lease unlock failed");
        }
    }
}

pub struct OverlayFreezeGuard<'a> {
    _lock_file: File,
    _guard: std::sync::RwLockWriteGuard<'a, ()>,
}

impl Drop for OverlayFreezeGuard<'_> {
    fn drop(&mut self) {
        // Closing this descriptor alone does not release a flock inherited
        // across fork. Unfreeze before admitting local mutations again.
        if let Err(error) = LockFileExt::unlock(&self._lock_file) {
            tracing::warn!(%error, "overlay freeze lease unlock failed");
        }
    }
}

// ---------------------------------------------------------------------------
// OverlayLookup implementation (read side for the resolver)
// ---------------------------------------------------------------------------

impl OverlayLookup for OverlayStore {
    fn get(&self, path: &str) -> Option<OverlayEntry> {
        let db = self.db.lock().unwrap_or_else(|e| {
            tracing::warn!("overlay db mutex was poisoned; recovering");
            e.into_inner()
        });
        Self::query_entry(&db, &clean_path(path)).ok().flatten()
    }

    fn list_by_prefix(&self, parent_path: &str) -> Vec<OverlayEntry> {
        let Ok(db) = self.db.lock() else {
            return Vec::new();
        };
        Self::query_by_prefix(&db, &clean_path(parent_path)).unwrap_or_default()
    }

    fn list_children_page(
        &self,
        parent_path: &str,
        after_name: Option<&str>,
        limit: usize,
    ) -> Vec<OverlayEntry> {
        let Ok(db) = self.db.lock() else {
            return Vec::new();
        };
        Self::query_children_page(&db, &clean_path(parent_path), after_name, limit)
            .unwrap_or_default()
    }

    fn base_path(&self, path: &str) -> Option<String> {
        let Ok(db) = self.db.lock() else {
            return None;
        };
        Self::query_base_path(&db, &clean_path(path)).ok().flatten()
    }
}

// ---------------------------------------------------------------------------
// OverlayWriter implementation (write side for the engine)
// ---------------------------------------------------------------------------

impl OverlayWriter for OverlayStore {
    fn get(&self, path: &str) -> Option<OverlayEntry> {
        OverlayLookup::get(self, path)
    }

    fn get_backing_path(&self, path: &str) -> Option<PathBuf> {
        let entry = OverlayLookup::get(self, path)?;
        if entry.is_deleted() {
            return None;
        }
        let backing = self.backing_path(&clean_path(path));
        if backing.exists() {
            Some(backing)
        } else {
            None
        }
    }

    fn create_file(&self, path: &str, mode: u32) -> Result<OverlayEntry> {
        let _write = self.begin_write()?;
        let path = clean_path(path);
        let backing = self.backing_path(&path);

        if let Some(parent) = backing.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&backing, [])?;
        set_path_permissions(&backing, mode)?;

        let now = Self::now_ns();
        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        Self::upsert_entry(
            &db,
            &path,
            "create",
            Some(&backing.to_string_lossy()),
            mode,
            0,
            now,
            EntryLineage::default(),
        )?;

        trace!(path = %path, "overlay create_file");
        Ok(OverlayEntry {
            path,
            kind: OverlayKind::Create,
            mode,
            size: 0,
            mtime_ns: now,
            node_type: NodeType::File,
        })
    }

    fn create_symlink(&self, path: &str, target: &str, mode: u32) -> Result<OverlayEntry> {
        let _write = self.begin_write()?;
        let path = clean_path(path);
        let backing = self.backing_path(&path);
        let mode = mode | 0o120_000;

        if let Some(parent) = backing.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Write the symlink target as the backing file content (git convention:
        // symlinks are stored as blob content containing the target path).
        std::fs::write(&backing, target.as_bytes())?;

        let now = Self::now_ns();
        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        Self::upsert_entry(
            &db,
            &path,
            "symlink",
            Some(&backing.to_string_lossy()),
            mode,
            target.len() as u64,
            now,
            EntryLineage::default(),
        )?;

        trace!(path = %path, target, "overlay create_symlink");
        Ok(OverlayEntry {
            path,
            kind: OverlayKind::Symlink,
            mode,
            size: target.len() as u64,
            mtime_ns: now,
            node_type: NodeType::Symlink,
        })
    }

    fn sync_path(&self, path: &str) -> Result<()> {
        if let Some(backing) = self.get_backing_path(&clean_path(path)) {
            std::fs::File::open(&backing)?.sync_all()?;
        }
        Ok(())
    }

    fn checkpoint(&self) -> Result<()> {
        self.checkpoint_wal()
    }

    fn write_file(&self, path: &str, offset: u64, data: &[u8]) -> Result<usize> {
        use std::io::{Seek, SeekFrom, Write};

        let _write = self.begin_write()?;
        let path = clean_path(path);

        // Phase 1: query the entry (hold lock briefly, then release).
        let (entry_kind, entry_mtime) = {
            let db = self.db.lock().map_err(|_| lock_poisoned())?;
            let entry = Self::query_entry(&db, &path)?
                .ok_or_else(|| CrabError::NotFound { path: path.clone() })?;
            if entry.is_deleted() {
                return Err(CrabError::NotFound { path });
            }
            (entry.kind, entry.mtime_ns)
        };

        // Phase 2: file I/O without holding the lock.
        let backing = self.backing_path(&path);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&backing)?;

        file.seek(SeekFrom::Start(offset))?;
        file.write_all(data)?;
        let n = data.len();

        let metadata = file.metadata()?;
        let new_size = metadata.len();
        let now = Self::now_ns();

        // Phase 3: update metadata (hold lock briefly). Re-query the entry
        // first to guard against a concurrent delete or modify race between
        // Phase 1 and now.
        {
            let db = self.db.lock().map_err(|_| lock_poisoned())?;
            let current = Self::query_entry(&db, &path)?;
            match current {
                Some(ref cur) if cur.is_deleted() => {
                    return Err(CrabError::NotFound { path: path.clone() });
                }
                Some(ref cur) if cur.mtime_ns != entry_mtime || cur.kind != entry_kind => {
                    return Err(CrabError::Internal(
                        "overlay entry changed during write".into(),
                    ));
                }
                None => {
                    return Err(CrabError::NotFound { path: path.clone() });
                }
                _ => { /* entry unchanged, safe to update */ }
            }
            Self::record_content_change(&db, &path, new_size, now)?;
        }

        trace!(path = %path, offset, written = n, new_size, "overlay write_file");
        Ok(n)
    }

    fn promote(
        &self,
        path: &str,
        mode: u32,
        content: &[u8],
        source_oid: Option<&str>,
    ) -> Result<OverlayEntry> {
        let _write = self.begin_write()?;
        let path = clean_path(path);
        let backing = self.backing_path(&path);

        if let Some(parent) = backing.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Write content atomically via tempfile + rename.
        let tmp = backing.with_extension("tmp");
        std::fs::write(&tmp, content)?;
        set_path_permissions(&tmp, mode)?;
        std::fs::rename(&tmp, &backing)?;

        let size = content.len() as u64;
        let now = Self::now_ns();
        let oid = source_oid.unwrap_or("");

        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        Self::upsert_entry(
            &db,
            &path,
            "modify",
            Some(&backing.to_string_lossy()),
            mode,
            size,
            now,
            EntryLineage {
                source_oid: oid,
                base_path: "",
            },
        )?;

        debug!(path = %path, size, source_oid = oid, "overlay promote");
        Ok(OverlayEntry {
            path,
            kind: OverlayKind::Modify,
            mode,
            size,
            mtime_ns: now,
            node_type: NodeType::File,
        })
    }

    fn remove(&self, path: &str) -> Result<()> {
        let _write = self.begin_write()?;
        let path = clean_path(path);

        // Delete backing file if it exists.
        let backing = self.backing_path(&path);
        if backing.exists() {
            let _ = std::fs::remove_file(&backing);
        }

        let now = Self::now_ns();
        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        if let Some(row) = Self::query_rename_row(&db, &path)?
            && is_overlay_only_creation(&row)
        {
            db.execute("DELETE FROM overlay_entries WHERE path = ?1", params![path])
                .map_err(map_sqlite_err)?;
            trace!(path = %path, "overlay remove discarded overlay-only entry");
            return Ok(());
        }
        Self::upsert_entry(
            &db,
            &path,
            "delete",
            None,
            0,
            0,
            now,
            EntryLineage::default(),
        )?;

        trace!(path = %path, "overlay remove");
        Ok(())
    }

    fn rename(&self, old_path: &str, new_path: &str) -> Result<()> {
        let _write = self.begin_write()?;
        let old_path = clean_path(old_path);
        let new_path = clean_path(new_path);

        let db = self.db.lock().map_err(|_| lock_poisoned())?;

        let entry = Self::query_entry(&db, &old_path)?.ok_or_else(|| CrabError::NotFound {
            path: old_path.clone(),
        })?;

        if entry.is_deleted() {
            return Err(CrabError::NotFound { path: old_path });
        }
        let source_row =
            Self::query_rename_row(&db, &old_path)?.ok_or_else(|| CrabError::NotFound {
                path: old_path.clone(),
            })?;
        let descendant_rows = if entry.node_type == NodeType::Dir {
            Self::query_descendant_rename_rows(&db, &old_path)?
        } else {
            Vec::new()
        };

        let new_backing_path = self.backing_path(&new_path);
        if let Some(parent) = new_backing_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let now = Self::now_ns();

        // DB transaction: rewrite the moved subtree, then mark the old root deleted.
        let tx = db.unchecked_transaction().map_err(map_sqlite_err)?;
        {
            tx.execute(
                "DELETE FROM overlay_entries WHERE path = ?1",
                params![old_path],
            )
            .map_err(map_sqlite_err)?;
            for row in &descendant_rows {
                tx.execute(
                    "DELETE FROM overlay_entries WHERE path = ?1",
                    params![row.path],
                )
                .map_err(map_sqlite_err)?;
            }

            let new_backing = source_row
                .backing_path
                .as_ref()
                .map(|_| self.backing_path(&new_path).to_string_lossy().into_owned());
            let new_kind = rename_destination_kind_for_row(&source_row, entry.node_type);

            Self::upsert_entry(
                &tx,
                &new_path,
                new_kind,
                new_backing.as_deref(),
                entry.mode,
                entry.size,
                now,
                EntryLineage {
                    source_oid: &source_row.source_oid,
                    base_path: &source_row.base_path,
                },
            )?;

            for row in &descendant_rows {
                let moved_path = move_descendant_path(&old_path, &new_path, &row.path);
                let moved_backing = row.backing_path.as_ref().map(|_| {
                    self.backing_path(&moved_path)
                        .to_string_lossy()
                        .into_owned()
                });
                Self::upsert_entry(
                    &tx,
                    &moved_path,
                    &row.kind,
                    moved_backing.as_deref(),
                    row.mode,
                    row.size,
                    row.mtime_ns,
                    EntryLineage {
                        source_oid: &row.source_oid,
                        base_path: &row.base_path,
                    },
                )?;
            }

            if !is_overlay_only_creation(&source_row) {
                Self::upsert_entry(
                    &tx,
                    &old_path,
                    "delete",
                    None,
                    0,
                    0,
                    now,
                    EntryLineage::default(),
                )?;
            }
        }
        tx.commit().map_err(map_sqlite_err)?;

        // Filesystem rename after successful commit.
        let old_backing = self.backing_path(&old_path);
        if old_backing.exists()
            && let Err(e) = std::fs::rename(&old_backing, &new_backing_path)
        {
            // DB committed but file didn't move. Attempt rollback.
            warn!(
                old_path = %old_path,
                new_path = %new_path,
                error = %e,
                "overlay rename: filesystem move failed after DB commit"
            );
            return Err(CrabError::Io(e));
        }

        debug!(old_path = %old_path, new_path = %new_path, "overlay rename");
        Ok(())
    }

    fn rename_base_subtree(&self, entries: &[BaseRenameEntry]) -> Result<()> {
        let _write = self.begin_write()?;
        let Some(root) = entries.first() else {
            return Ok(());
        };

        let old_root = clean_path(&root.old_path);
        let new_root = clean_path(&root.new_path);
        let old_backing = self.backing_path(&old_root);
        let new_backing = self.backing_path(&new_root);

        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        let moved_overlay_rows = Self::query_descendant_rename_rows(&db, &old_root)?;
        let now = Self::now_ns();

        let tx = db.unchecked_transaction().map_err(map_sqlite_err)?;
        {
            for row in &moved_overlay_rows {
                tx.execute(
                    "DELETE FROM overlay_entries WHERE path = ?1",
                    params![row.path],
                )
                .map_err(map_sqlite_err)?;
            }

            for entry in entries {
                let old_path = clean_path(&entry.old_path);
                let new_path = clean_path(&entry.new_path);
                let source_oid = entry.source_oid.as_deref().unwrap_or("");
                Self::upsert_entry(
                    &tx,
                    &new_path,
                    "rename",
                    None,
                    entry.mode,
                    entry.size,
                    now,
                    EntryLineage {
                        source_oid,
                        base_path: &old_path,
                    },
                )?;
                Self::upsert_entry(
                    &tx,
                    &old_path,
                    "delete",
                    None,
                    0,
                    0,
                    now,
                    EntryLineage::default(),
                )?;
            }

            for row in &moved_overlay_rows {
                let moved_path = move_descendant_path(&old_root, &new_root, &row.path);
                let moved_backing = row.backing_path.as_ref().map(|_| {
                    self.backing_path(&moved_path)
                        .to_string_lossy()
                        .into_owned()
                });
                Self::upsert_entry(
                    &tx,
                    &moved_path,
                    &row.kind,
                    moved_backing.as_deref(),
                    row.mode,
                    row.size,
                    row.mtime_ns,
                    EntryLineage {
                        source_oid: &row.source_oid,
                        base_path: &row.base_path,
                    },
                )?;
            }
        }
        tx.commit().map_err(map_sqlite_err)?;

        if old_backing.exists() {
            if let Some(parent) = new_backing.parent() {
                std::fs::create_dir_all(parent)?;
            }
            remove_backing_path(&new_backing)?;
            std::fs::rename(&old_backing, &new_backing)?;
        }

        debug!(old_path = %old_root, new_path = %new_root, entries = entries.len(), "overlay base rename");
        Ok(())
    }

    fn mkdir(&self, path: &str, mode: u32) -> Result<()> {
        let _write = self.begin_write()?;
        let path = clean_path(path);
        let backing = self.backing_path(&path);
        std::fs::create_dir_all(&backing)?;

        let now = Self::now_ns();
        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        Self::upsert_entry(
            &db,
            &path,
            "mkdir",
            Some(&backing.to_string_lossy()),
            mode,
            0,
            now,
            EntryLineage::default(),
        )?;

        trace!(path = %path, "overlay mkdir");
        Ok(())
    }

    fn rmdir(&self, path: &str) -> Result<()> {
        let _write = self.begin_write()?;
        let path = clean_path(path);
        let backing = self.backing_path(&path);

        // Only remove if empty.
        if backing.exists() {
            std::fs::remove_dir(&backing).map_err(|e| {
                if e.kind() == std::io::ErrorKind::Other
                    || e.to_string().contains("not empty")
                    || e.to_string().contains("Directory not empty")
                {
                    CrabError::Forbidden {
                        path: format!("directory not empty: {path}"),
                    }
                } else {
                    CrabError::Io(e)
                }
            })?;
        }

        let now = Self::now_ns();
        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        if let Some(row) = Self::query_rename_row(&db, &path)?
            && is_overlay_only_creation(&row)
        {
            db.execute("DELETE FROM overlay_entries WHERE path = ?1", params![path])
                .map_err(map_sqlite_err)?;
            trace!(path = %path, "overlay rmdir discarded overlay-only entry");
            return Ok(());
        }
        Self::upsert_entry(
            &db,
            &path,
            "delete",
            None,
            0,
            0,
            now,
            EntryLineage::default(),
        )?;

        trace!(path = %path, "overlay rmdir");
        Ok(())
    }

    fn set_mtime(&self, path: &str, mtime_ns: i64) -> Result<()> {
        let _write = self.begin_write()?;
        let path = clean_path(path);
        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        db.execute(
            "UPDATE overlay_entries SET mtime_unix_ns = ?1 WHERE path = ?2",
            params![mtime_ns, path],
        )
        .map_err(map_sqlite_err)?;
        trace!(path = %path, mtime_ns, "overlay set_mtime");
        Ok(())
    }

    fn set_mode(&self, path: &str, mode: u32) -> Result<()> {
        let _write = self.begin_write()?;
        let path = clean_path(path);
        let entry = OverlayLookup::get(self, &path)
            .ok_or_else(|| CrabError::NotFound { path: path.clone() })?;
        if entry.is_deleted() {
            return Err(CrabError::NotFound { path });
        }

        let mode = mode_with_existing_type(entry.mode, mode);
        if let Some(backing) = self.get_backing_path(&path) {
            set_path_permissions(&backing, mode)?;
        }

        let now = Self::now_ns();
        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        db.execute(
            "UPDATE overlay_entries SET mode = ?1, mtime_unix_ns = ?2 WHERE path = ?3",
            params![i64::from(mode), now, path],
        )
        .map_err(map_sqlite_err)?;
        trace!(path = %path, mode, "overlay set_mode");
        Ok(())
    }

    fn mutate_content(
        &self,
        path: Option<&str>,
        file: &File,
        mtime_ns: i64,
        mutation: &mut dyn FnMut(&File) -> Result<()>,
    ) -> Result<()> {
        let _write = self.begin_write()?;
        let path = path.map(clean_path);
        if let Some(path) = &path {
            let backing = self
                .get_backing_path(path)
                .ok_or_else(|| CrabError::NotFound { path: path.clone() })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let current = std::fs::metadata(backing)?;
                let captured = file.metadata()?;
                if current.dev() != captured.dev() || current.ino() != captured.ino() {
                    return Err(CrabError::NotFound { path: path.clone() });
                }
            }
            #[cfg(not(unix))]
            let _ = backing;
        }
        // Admission precedes native file I/O and remains held through metadata.
        // Checking only at the SQL update would let a rejected write change
        // bytes while another process publishes its frozen overlay records.
        mutation(file)?;
        if let Some(path) = path {
            let size = file.metadata()?.len();
            let db = self.db.lock().map_err(|_| lock_poisoned())?;
            Self::record_content_change(&db, &path, size, mtime_ns)?;
        }
        Ok(())
    }

    fn promote_from_file(
        &self,
        path: &str,
        mode: u32,
        size: u64,
        source_oid: Option<&str>,
    ) -> Result<OverlayEntry> {
        let _write = self.begin_write()?;
        let path = clean_path(path);
        let backing = self.backing_path(&path);

        let now = Self::now_ns();
        let oid = source_oid.unwrap_or("");
        set_path_permissions(&backing, mode)?;

        let db = self.db.lock().map_err(|_| lock_poisoned())?;
        Self::upsert_entry(
            &db,
            &path,
            "modify",
            Some(&backing.to_string_lossy()),
            mode,
            size,
            now,
            EntryLineage {
                source_oid: oid,
                base_path: "",
            },
        )?;

        debug!(path = %path, size, source_oid = oid, "overlay promote_from_file");
        Ok(OverlayEntry {
            path,
            kind: OverlayKind::Modify,
            mode,
            size,
            mtime_ns: now,
            node_type: NodeType::File,
        })
    }

    fn backing_path_for(&self, path: &str) -> PathBuf {
        self.backing_path(&clean_path(path))
    }
}

// ---------------------------------------------------------------------------
// Reconcile helper type
// ---------------------------------------------------------------------------

/// Minimal base-node info needed by [`OverlayStore::reconcile`].
pub struct ReconcileBaseInfo {
    /// Whether the base node is a directory.
    pub is_dir: bool,
    /// Git blob OID of the base node (for OID-aware reconciliation).
    pub object_oid: Option<String>,
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Intermediate row from SQLite before conversion to `OverlayEntry`.
struct RawEntry {
    path: String,
    kind: String,
    #[allow(dead_code)]
    backing_path: Option<String>,
    mode: u32,
    size: u64,
    mtime_ns: i64,
}

struct RenameRow {
    path: String,
    kind: String,
    backing_path: Option<String>,
    mode: u32,
    size: u64,
    mtime_ns: i64,
    source_oid: String,
    base_path: String,
}

#[derive(Clone, Copy, Default)]
struct EntryLineage<'a> {
    source_oid: &'a str,
    base_path: &'a str,
}

impl RawEntry {
    fn into_overlay_entry(self) -> OverlayEntry {
        let kind = parse_overlay_kind(&self.kind);

        let node_type = node_type_from_mode(self.mode).unwrap_or(match kind {
            OverlayKind::Mkdir => NodeType::Dir,
            OverlayKind::Symlink => NodeType::Symlink,
            _ => NodeType::File,
        });

        OverlayEntry {
            path: self.path,
            kind,
            mode: self.mode,
            size: self.size,
            mtime_ns: self.mtime_ns,
            node_type,
        }
    }
}

fn parse_overlay_kind(kind: &str) -> OverlayKind {
    match kind {
        "create" => OverlayKind::Create,
        "delete" => OverlayKind::Delete,
        "rename" => OverlayKind::Rename,
        "mkdir" => OverlayKind::Mkdir,
        "symlink" => OverlayKind::Symlink,
        // "modify" and any unknown kind default to Modify.
        _ => OverlayKind::Modify,
    }
}

fn rename_destination_kind(node_type: NodeType) -> &'static str {
    match node_type {
        NodeType::Dir => "mkdir",
        NodeType::Symlink => "symlink",
        NodeType::File => "rename",
    }
}

fn rename_destination_kind_for_row(row: &RenameRow, node_type: NodeType) -> &str {
    if is_overlay_only_creation(row) {
        return &row.kind;
    }
    if row.base_path.is_empty() {
        rename_destination_kind(node_type)
    } else {
        &row.kind
    }
}

fn is_overlay_only_creation(row: &RenameRow) -> bool {
    row.source_oid.is_empty()
        && row.base_path.is_empty()
        && matches!(row.kind.as_str(), "create" | "rename" | "symlink" | "mkdir")
}

fn move_descendant_path(old_root: &str, new_root: &str, path: &str) -> String {
    let old_prefix = format!("{old_root}/");
    let suffix = path.strip_prefix(&old_prefix).unwrap_or(path);
    format!("{new_root}/{suffix}")
}

fn node_type_from_mode(mode: u32) -> Option<NodeType> {
    match mode & 0o170_000 {
        0o040_000 => Some(NodeType::Dir),
        0o100_000 => Some(NodeType::File),
        0o120_000 => Some(NodeType::Symlink),
        _ => None,
    }
}

fn non_empty_string(value: String) -> Option<String> {
    if value.is_empty() { None } else { Some(value) }
}

/// Normalize a path: strip leading `/`, trim trailing `/`.
fn clean_path(path: &str) -> String {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return String::new();
    }
    if trimmed.len() == path.len() {
        path.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn map_sqlite_err(e: rusqlite::Error) -> CrabError {
    CrabError::Internal(format!("overlay sqlite: {e}"))
}

fn checkpoint_wal(db: &Connection) -> Result<()> {
    db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .map_err(map_sqlite_err)
}

fn lock_poisoned() -> CrabError {
    CrabError::Internal("overlay store mutex poisoned".into())
}

fn mode_with_existing_type(existing_mode: u32, requested_mode: u32) -> u32 {
    let file_type = existing_mode & 0o170_000;
    if file_type == 0 {
        requested_mode
    } else {
        file_type | (requested_mode & 0o7777)
    }
}

fn remove_backing_path(path: &Path) -> Result<()> {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        std::fs::remove_dir_all(path)?;
    } else {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

fn clear_directory_contents(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)?;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        remove_backing_path(&entry.path())?;
    }
    Ok(())
}

#[cfg(unix)]
fn set_path_permissions(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let perms = std::fs::Permissions::from_mode(mode & 0o7777);
    std::fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(not(unix))]
fn set_path_permissions(_path: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

/// Recursively walk a directory and collect all file paths.
fn walk_dir_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    if !dir.is_dir() {
        return Ok(files);
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in std::fs::read_dir(&current)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                files.push(path);
            }
        }
    }
    Ok(files)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
#[path = "overlay_tests.rs"]
mod tests;
