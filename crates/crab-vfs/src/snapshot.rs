//! Snapshot store: committed tree as a flat SQLite table.
//!
//! Stores the base tree (committed state) as `(generation, path) → BaseNode`
//! entries in a SQLite database. The snapshot builder walks the git tree at
//! HEAD using `gix-traverse` and detects pointer blobs via `is_pointer`.
//!
//! Generations enable atomic snapshot swaps: a new generation is published
//! while the old one remains readable until pruned.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use gix_hash::ObjectId;
use gix_object::bstr::{BStr, BString, ByteSlice};
use gix_object::{Find, FindExt};
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};
use tracing::{debug, info};

use crate::blob::FilePointer;
use crate::core::error::{CrabError, Result};
use crab_types::pointer::MAX_POINTER_SIZE;
#[cfg(test)]
use crab_types::pointer::Pointer;

pub const SNAPSHOT_DB_FILE: &str = "snapshot.sqlite";

const STATE_HEAD_OID: &str = "head_oid";
const STATE_REF_NAME: &str = "ref_name";
const STATE_GENERATION: &str = "generation";
const SNAPSHOT_DB_NAME: &str = "snapshot.sqlite";

// --- Public types ---

/// The type of a node in the base tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeType {
    File,
    Dir,
    Symlink,
}

/// A node in the base tree (committed state).
///
/// Small files carry an `object_oid` (git blob SHA-1 hex) for content
/// stored in git packs. Large files carry a `Pointer` with the file hash,
/// size, and optional shard hint for crab-tracked content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseNode {
    /// Path relative to the repository root (forward-slash separated).
    pub path: String,
    /// File, Dir, or Symlink.
    pub node_type: NodeType,
    /// Unix file mode (e.g. 0o100644, 0o040000, 0o120000).
    pub mode: u32,
    /// Git blob OID as hex string (for small files stored in packs).
    pub object_oid: Option<String>,
    /// External Crab or Git LFS content named by the Git blob.
    pub pointer: Option<FilePointer>,
    /// Original file size in bytes.
    pub size: u64,
}

/// Snapshot store backed by SQLite.
pub struct SnapshotStore {
    conn: Mutex<Connection>,
    pins: Arc<Mutex<BTreeMap<i64, usize>>>,
}

pub(crate) struct SnapshotPin {
    generation: i64,
    pins: Arc<Mutex<BTreeMap<i64, usize>>>,
}

impl Drop for SnapshotPin {
    fn drop(&mut self) {
        let mut pins = self
            .pins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = pins.get_mut(&self.generation) {
            *count -= 1;
            if *count == 0 {
                pins.remove(&self.generation);
            }
        }
    }
}

impl SnapshotStore {
    /// Open or create a snapshot store at the given path.
    pub fn open_or_create(path: &Path) -> Result<Self> {
        let conn = match open_snapshot_db(path) {
            Ok(conn) => conn,
            Err(e) if should_recreate_snapshot(&e) && path.exists() => {
                info!(path = %path.display(), error = %e, "snapshot SQLite open failed, recreating");
                remove_sqlite_files(path)?;
                open_snapshot_db(path)?
            }
            Err(e) => return Err(e),
        };

        let store = Self {
            conn: Mutex::new(conn),
            pins: Arc::default(),
        };
        Ok(store)
    }

    /// Open an existing snapshot database without schema changes or recovery.
    pub fn open_existing(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(map_sqlite_err)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(map_sqlite_err)?;
        Ok(Self {
            conn: Mutex::new(conn),
            pins: Arc::default(),
        })
    }

    pub(crate) fn pin_generation(
        &self,
        generation: i64,
    ) -> Result<(SnapshotPin, Option<(String, String)>)> {
        // The mount owner must share this store with every live publisher.
        // Register while holding the connection so pruning cannot pass admission.
        let conn = self.connection()?;
        let head = conn
            .query_row(
                "SELECT head_oid, ref_name FROM generations_v1 WHERE generation = ?1",
                params![generation],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(map_sqlite_err)?;
        if head.is_none() && (generation != 0 || generation_from_connection(&conn)?.is_some()) {
            return Err(CrabError::Internal(format!(
                "snapshot generation {generation} is unavailable"
            )));
        }
        let mut pins = self
            .pins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *pins.entry(generation).or_default() += 1;
        Ok((
            SnapshotPin {
                generation,
                pins: Arc::clone(&self.pins),
            },
            head,
        ))
    }

    /// Atomically publish a new generation of the base tree.
    ///
    /// Inserts all `nodes` under the next generation number, updates the
    /// HEAD OID and ref name in the state table, and prunes old generations
    /// (keeping current, previous and pinned generations).
    pub fn publish_generation(
        &self,
        head_oid: &str,
        ref_name: &str,
        nodes: &[BaseNode],
    ) -> Result<()> {
        let mut conn = self.connection()?;
        let tx = conn.transaction().map_err(map_sqlite_err)?;
        let next_gen = generation_from_connection(&tx)?
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| CrabError::Internal("snapshot generation exhausted".into()))?;

        {
            let mut node_stmt = tx
                .prepare(
                    "INSERT OR REPLACE INTO base_nodes_v1 (generation, path, node)
                     VALUES (?1, ?2, ?3)",
                )
                .map_err(map_sqlite_err)?;
            let mut child_stmt = tx
                .prepare(
                    "INSERT OR REPLACE INTO base_children_v1
                     (generation, parent_path, name, path) VALUES (?1, ?2, ?3, ?4)",
                )
                .map_err(map_sqlite_err)?;
            for node in nodes {
                let value = serialize_base_node(node);
                node_stmt
                    .execute(params![next_gen, node.path.as_str(), value.as_slice()])
                    .map_err(map_sqlite_err)?;
                let (parent_path, name) = parent_and_name(&node.path);
                child_stmt
                    .execute(params![next_gen, parent_path, name, node.path.as_str()])
                    .map_err(map_sqlite_err)?;
            }
        }

        tx.execute(
            "INSERT INTO generations_v1 (generation, head_oid, ref_name) VALUES (?1, ?2, ?3)",
            params![next_gen, head_oid, ref_name],
        )
        .map_err(map_sqlite_err)?;
        set_state_in_tx(&tx, STATE_HEAD_OID, head_oid)?;
        set_state_in_tx(&tx, STATE_REF_NAME, ref_name)?;
        set_state_in_tx(&tx, STATE_GENERATION, &next_gen.to_string())?;
        tx.commit().map_err(map_sqlite_err)?;
        drop(conn);

        debug!(
            generation = next_gen,
            head_oid,
            ref_name,
            node_count = nodes.len(),
            "published snapshot generation"
        );

        // Retain live views as well as the current and previous generations.
        self.prune_old_generations(next_gen)?;

        Ok(())
    }

    /// Build and atomically publish a Git tree without materializing all nodes in memory.
    pub fn publish_generation_from_git(
        &self,
        git_dir: &Path,
        head_oid: &str,
        ref_name: &str,
        reader: Option<&crab_read::PointerReader>,
    ) -> Result<usize> {
        let mut conn = self.connection()?;
        let tx = conn.transaction().map_err(map_sqlite_err)?;
        let next_gen = generation_from_connection(&tx)?
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| CrabError::Internal("snapshot generation exhausted".into()))?;
        let mut node_count = 0usize;

        {
            let mut node_stmt = tx
                .prepare(
                    "INSERT OR REPLACE INTO base_nodes_v1 (generation, path, node)
                     VALUES (?1, ?2, ?3)",
                )
                .map_err(map_sqlite_err)?;
            let mut child_stmt = tx
                .prepare(
                    "INSERT OR REPLACE INTO base_children_v1
                     (generation, parent_path, name, path) VALUES (?1, ?2, ?3, ?4)",
                )
                .map_err(map_sqlite_err)?;
            walk_snapshot(git_dir, head_oid, reader, |node| {
                let value = serialize_base_node(&node);
                node_stmt
                    .execute(params![next_gen, node.path.as_str(), value.as_slice()])
                    .map_err(map_sqlite_err)?;
                let (parent_path, name) = parent_and_name(&node.path);
                child_stmt
                    .execute(params![next_gen, parent_path, name, node.path.as_str()])
                    .map_err(map_sqlite_err)?;
                node_count = node_count.saturating_add(1);
                Ok(())
            })?;
        }

        tx.execute(
            "INSERT INTO generations_v1 (generation, head_oid, ref_name) VALUES (?1, ?2, ?3)",
            params![next_gen, head_oid, ref_name],
        )
        .map_err(map_sqlite_err)?;
        set_state_in_tx(&tx, STATE_HEAD_OID, head_oid)?;
        set_state_in_tx(&tx, STATE_REF_NAME, ref_name)?;
        set_state_in_tx(&tx, STATE_GENERATION, &next_gen.to_string())?;
        tx.commit().map_err(map_sqlite_err)?;
        drop(conn);

        debug!(
            generation = next_gen,
            head_oid, ref_name, node_count, "published streamed snapshot generation"
        );
        self.prune_old_generations(next_gen)?;
        Ok(node_count)
    }

    /// Look up a single node by generation and path.
    pub fn get_node(&self, generation: i64, path: &str) -> Result<Option<BaseNode>> {
        let conn = self.connection()?;
        conn.query_row(
            "SELECT node FROM base_nodes_v1 WHERE generation = ?1 AND path = ?2",
            params![generation, path],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()
        .map_err(map_sqlite_err)?
        .map(|bytes| deserialize_base_node(&bytes))
        .transpose()
    }

    /// List immediate children of `parent_path` in the given generation.
    ///
    /// For the root directory, pass an empty string.
    pub fn list_children(&self, generation: i64, parent_path: &str) -> Result<Vec<BaseNode>> {
        let conn = self.connection()?;
        let mut stmt = conn
            .prepare(
                "SELECT node.node
                 FROM base_children_v1 AS child
                 JOIN base_nodes_v1 AS node
                   ON node.generation = child.generation AND node.path = child.path
                 WHERE child.generation = ?1 AND child.parent_path = ?2
                 ORDER BY child.name",
            )
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map(params![generation, parent_path], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .map_err(map_sqlite_err)?;
        rows.map(|row| deserialize_base_node(&row.map_err(map_sqlite_err)?))
            .collect()
    }

    /// List at most `limit` immediate children after `after_name`.
    pub fn list_children_page(
        &self,
        generation: i64,
        parent_path: &str,
        after_name: Option<&str>,
        limit: usize,
    ) -> Result<Vec<BaseNode>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let conn = self.connection()?;
        let mut stmt = conn
            .prepare(
                "SELECT node.node
                 FROM base_children_v1 AS child
                 JOIN base_nodes_v1 AS node
                   ON node.generation = child.generation AND node.path = child.path
                 WHERE child.generation = ?1 AND child.parent_path = ?2 AND child.name > ?3
                 ORDER BY child.name LIMIT ?4",
            )
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map(
                params![generation, parent_path, after_name.unwrap_or(""), limit],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .map_err(map_sqlite_err)?;
        rows.map(|row| deserialize_base_node(&row.map_err(map_sqlite_err)?))
            .collect()
    }

    /// Return the current generation number, or `None` if no generation
    /// has been published yet.
    pub fn current_generation(&self) -> Result<Option<i64>> {
        let conn = self.connection()?;
        generation_from_connection(&conn)
    }

    /// Return the stored HEAD OID, if any.
    pub fn head_oid(&self) -> Result<Option<String>> {
        self.get_state(STATE_HEAD_OID)
    }

    /// Return the stored ref name, if any.
    pub fn ref_name(&self) -> Result<Option<String>> {
        self.get_state(STATE_REF_NAME)
    }

    /// Classify a fetched blob and update its node without a full republish.
    ///
    /// Blobless snapshots cannot distinguish ordinary blobs from Crab
    /// pointers until Git fetches the object. This updates both logical size
    /// and pointer metadata atomically once the promised blob is available.
    pub fn update_node_from_blob(
        &self,
        generation: i64,
        path: &str,
        blob: &[u8],
        reader: Option<&crab_read::PointerReader>,
    ) -> Result<(u64, Option<FilePointer>)> {
        let (size, pointer) = classify_blob(blob, reader)?;
        let mut conn = self.connection()?;
        let tx = conn.transaction().map_err(map_sqlite_err)?;
        let existing = tx
            .query_row(
                "SELECT node FROM base_nodes_v1 WHERE generation = ?1 AND path = ?2",
                params![generation, path],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()
            .map_err(map_sqlite_err)?;

        let Some(existing) = existing else {
            debug!(
                generation,
                path, "update_node_from_blob: node not found, skipping"
            );
            return Ok((size, pointer));
        };

        let mut node = deserialize_base_node(&existing)?;
        if matches!(crab_git::classify(blob), crab_git::PointerKind::Crab(_)) {
            let actual = crab_git::pointer_intent::blob_id(blob).map_err(|source| {
                CrabError::Internal(format!("literal candidate identity: {source}"))
            })?;
            if node.object_oid.as_deref() != Some(actual.to_string().as_str()) {
                return Err(CrabError::Internal(
                    "fetched pointer candidate differs from snapshot Git identity".into(),
                ));
            }
        }
        node.size = size;
        node.pointer = pointer.clone();
        let value = serialize_base_node(&node);
        tx.execute(
            "UPDATE base_nodes_v1 SET node = ?3 WHERE generation = ?1 AND path = ?2",
            params![generation, path, value.as_slice()],
        )
        .map_err(map_sqlite_err)?;
        tx.commit().map_err(map_sqlite_err)?;

        debug!(
            generation,
            path,
            size,
            pointer = pointer.is_some(),
            "classified fetched blob"
        );
        Ok((size, pointer))
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| CrabError::Internal("snapshot SQLite connection poisoned".into()))
    }

    fn get_state(&self, key: &str) -> Result<Option<String>> {
        let conn = self.connection()?;
        conn.query_row(
            "SELECT value FROM state_v1 WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sqlite_err)
    }

    /// Prune unpinned generations older than `current - 1`.
    fn prune_old_generations(&self, current: i64) -> Result<()> {
        let keep_min = current.saturating_sub(1);
        if keep_min <= 0 {
            return Ok(());
        }

        let mut conn = self.connection()?;
        let pins = self
            .pins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = conn.transaction().map_err(map_sqlite_err)?;
        let mut children_pruned = 0;
        let mut nodes_pruned = 0;
        let mut lower = 0;
        // Delete indexed gaps between pins, never scanning a pinned tree's rows
        // on each refresh. Dropped pins become reclaimable on the next publish.
        for upper in pins
            .range(..keep_min)
            .map(|(&generation, _)| generation)
            .chain(std::iter::once(keep_min))
        {
            if lower >= upper {
                lower = upper.saturating_add(1);
                continue;
            }
            children_pruned += tx
                .execute(
                    "DELETE FROM base_children_v1 WHERE generation >= ?1 AND generation < ?2",
                    params![lower, upper],
                )
                .map_err(map_sqlite_err)?;
            nodes_pruned += tx
                .execute(
                    "DELETE FROM base_nodes_v1 WHERE generation >= ?1 AND generation < ?2",
                    params![lower, upper],
                )
                .map_err(map_sqlite_err)?;
            tx.execute(
                "DELETE FROM generations_v1 WHERE generation >= ?1 AND generation < ?2",
                params![lower, upper],
            )
            .map_err(map_sqlite_err)?;
            lower = upper.saturating_add(1);
        }
        tx.commit().map_err(map_sqlite_err)?;
        if nodes_pruned > 0 || children_pruned > 0 {
            debug!(
                nodes_pruned,
                children_pruned, keep_min, "pruned old snapshot generations"
            );
        }

        Ok(())
    }
}

fn generation_from_connection(conn: &Connection) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT value FROM state_v1 WHERE key = ?1",
        params![STATE_GENERATION],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(map_sqlite_err)?
    .map(|value| {
        value
            .parse()
            .map_err(|error| CrabError::Internal(format!("bad generation value: {error}")))
    })
    .transpose()
}

fn open_snapshot_db(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let conn = Connection::open(path).map_err(map_sqlite_err)?;
    configure_snapshot_connection(&conn)?;
    initialize_snapshot_schema(&conn)?;
    Ok(conn)
}

fn configure_snapshot_connection(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(map_sqlite_err)?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(map_sqlite_err)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(map_sqlite_err)?;
    Ok(())
}

fn initialize_snapshot_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS base_nodes_v1 (
            generation INTEGER NOT NULL,
            path TEXT NOT NULL COLLATE BINARY,
            node BLOB NOT NULL,
            PRIMARY KEY (generation, path)
        ) WITHOUT ROWID;

        CREATE TABLE IF NOT EXISTS generations_v1 (
            generation INTEGER PRIMARY KEY NOT NULL,
            head_oid TEXT NOT NULL,
            ref_name TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS state_v1 (
            key TEXT PRIMARY KEY NOT NULL,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS base_children_v1 (
            generation  INTEGER NOT NULL,
            parent_path TEXT NOT NULL COLLATE BINARY,
            name        TEXT NOT NULL COLLATE BINARY,
            path        TEXT NOT NULL COLLATE BINARY,
            PRIMARY KEY (generation, parent_path, name)
        ) WITHOUT ROWID;
        ",
    )
    .map_err(map_sqlite_err)
}

fn set_state_in_tx(tx: &rusqlite::Transaction<'_>, key: &str, value: &str) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO state_v1 (key, value) VALUES (?1, ?2)",
        params![key, value],
    )
    .map_err(map_sqlite_err)?;
    Ok(())
}

fn parent_and_name(path: &str) -> (&str, &str) {
    path.rsplit_once('/')
        .map_or(("", path), |(parent, name)| (parent, name))
}

fn remove_sqlite_files(path: &Path) -> Result<()> {
    for candidate in [path.to_path_buf(), wal_path(path), shm_path(path)] {
        if let Err(e) = std::fs::remove_file(&candidate)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(CrabError::Io(e));
        }
    }
    Ok(())
}

fn wal_path(path: &Path) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("{}-wal", path.display()))
}

fn shm_path(path: &Path) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("{}-shm", path.display()))
}

fn should_recreate_snapshot(e: &CrabError) -> bool {
    let CrabError::Internal(message) = e else {
        return false;
    };
    message.contains("not a database")
        || message.contains("database disk image is malformed")
        || message.contains("file is not a database")
        || message.contains("unable to open database file")
}

fn map_sqlite_err(e: rusqlite::Error) -> CrabError {
    match &e {
        rusqlite::Error::SqliteFailure(err, _)
            if matches!(
                err.code,
                ErrorCode::NotADatabase
                    | ErrorCode::DatabaseCorrupt
                    | ErrorCode::CannotOpen
                    | ErrorCode::SchemaChanged
            ) =>
        {
            CrabError::Internal(e.to_string())
        }
        _ => CrabError::Internal(format!("snapshot SQLite error: {e}")),
    }
}

// --- Snapshot builder (task 44.3) ---

/// Walk the git tree at `head_oid` and produce a flat list of `BaseNode`s.
pub fn build_snapshot(git_dir: &Path, head_oid_hex: &str) -> Result<Vec<BaseNode>> {
    let mut nodes = Vec::new();
    walk_snapshot(git_dir, head_oid_hex, None, |node| {
        nodes.push(node);
        Ok(())
    })?;
    debug!(node_count = nodes.len(), "snapshot build complete");
    Ok(nodes)
}

fn walk_snapshot(
    git_dir: &Path,
    head_oid_hex: &str,
    reader: Option<&crab_read::PointerReader>,
    mut visit_node: impl FnMut(BaseNode) -> Result<()>,
) -> Result<()> {
    let objects_dir = crab_git::discover::resolve_common_dir(git_dir).join("objects");
    if !objects_dir.is_dir() {
        return Err(CrabError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("git objects directory not found: {}", objects_dir.display()),
        )));
    }

    let odb = gix_odb::at(&objects_dir).map_err(|e| {
        CrabError::Internal(format!(
            "failed to open git ODB at {}: {e}",
            objects_dir.display()
        ))
    })?;

    let head_oid = ObjectId::from_hex(head_oid_hex.as_bytes())
        .map_err(|e| CrabError::Internal(format!("invalid HEAD OID {head_oid_hex}: {e}")))?;

    let tree_id = {
        let mut buf = Vec::new();
        let mut commit_iter = odb
            .find_commit_iter(&head_oid, &mut buf)
            .map_err(|e| CrabError::Internal(format!("failed to read commit {head_oid}: {e}")))?;
        commit_iter.tree_id().map_err(|e| {
            CrabError::Internal(format!("failed to parse tree from commit {head_oid}: {e}"))
        })?
    };

    let mut visitor = SnapshotTreeVisitor::new(|path, oid, mode| {
        if let Some(node) = snapshot_node_from_entry(&odb, path, oid, mode, reader)? {
            visit_node(node)?;
        }
        Ok(())
    });
    let mut state = gix_traverse::tree::depthfirst::State::default();
    gix_traverse::tree::depthfirst(tree_id, &mut state, &odb, &mut visitor)
        .map_err(|e| CrabError::Internal(format!("tree walk error: {e}")))?;
    if let Some(error) = visitor.error {
        return Err(error);
    }
    Ok(())
}

fn snapshot_node_from_entry<O>(
    odb: &O,
    path: BString,
    oid: ObjectId,
    entry_mode: gix_object::tree::EntryMode,
    reader: Option<&crab_read::PointerReader>,
) -> Result<Option<BaseNode>>
where
    O: Find + gix_odb::Header,
{
    let mode = u32::from(entry_mode.value());
    let path = path.to_str_lossy().into_owned();
    let node_type = match entry_mode.kind() {
        gix_object::tree::EntryKind::Tree => NodeType::Dir,
        gix_object::tree::EntryKind::Link => NodeType::Symlink,
        gix_object::tree::EntryKind::Commit => return Ok(None),
        _ => NodeType::File,
    };
    if node_type == NodeType::Dir {
        return Ok(Some(BaseNode {
            path,
            node_type,
            mode,
            object_oid: None,
            pointer: None,
            size: 0,
        }));
    }

    let oid_hex = oid.to_string();
    let Some(header) = gix_odb::Header::try_header(odb, &oid)
        .map_err(|e| CrabError::Internal(format!("failed to read blob header {oid_hex}: {e}")))?
    else {
        return Ok(Some(BaseNode {
            path,
            node_type,
            mode,
            object_oid: Some(oid_hex),
            pointer: None,
            size: 0,
        }));
    };
    if header.kind() != gix_object::Kind::Blob {
        return Err(CrabError::Internal(format!(
            "tree entry {path} references non-blob object {oid_hex}"
        )));
    }

    let mut size = header.size();
    let mut pointer = None;
    if size <= MAX_POINTER_SIZE.max(crab_git::lfs_pointer::MAX_LFS_POINTER_SIZE) as u64 {
        let mut blob_buf =
            Vec::with_capacity(MAX_POINTER_SIZE.max(crab_git::lfs_pointer::MAX_LFS_POINTER_SIZE));
        let data = odb
            .try_find(&oid, &mut blob_buf)
            .map_err(|e| CrabError::Internal(format!("failed to read blob {oid_hex}: {e}")))?
            .ok_or_else(|| {
                CrabError::Internal(format!("blob {oid_hex} disappeared during snapshot build"))
            })?;
        if data.kind != gix_object::Kind::Blob {
            return Err(CrabError::Internal(format!(
                "tree entry {path} references non-blob object {oid_hex}"
            )));
        }
        if matches!(
            crab_git::classify(data.data),
            crab_git::PointerKind::Crab(_)
        ) {
            data.verify_checksum(&oid).map_err(|source| {
                CrabError::Internal(format!(
                    "literal candidate checksum differs from {oid}: {source}"
                ))
            })?;
        }
        (size, pointer) = classify_blob(data.data, reader)?;
    }

    Ok(Some(BaseNode {
        path,
        node_type,
        mode,
        object_oid: Some(oid_hex),
        pointer,
        size,
    }))
}

pub(crate) fn classify_blob(
    blob: &[u8],
    reader: Option<&crab_read::PointerReader>,
) -> Result<(u64, Option<FilePointer>)> {
    if matches!(crab_git::classify(blob), crab_git::PointerKind::Crab(_)) {
        let oid = crab_git::pointer_intent::blob_id(blob).map_err(|source| {
            CrabError::Internal(format!("literal candidate identity: {source}"))
        })?;
        if reader.map_or(Ok(false), |reader| {
            reader.is_literal_blob(&oid.to_string(), blob.len() as u64)
        })? {
            return Ok((blob.len() as u64, None));
        }
    }
    // None is reserved for explicitly non-catalog sources; captured Root2 mounts pass their reader.
    let pointer = FilePointer::classify(blob)?;
    let size = pointer
        .as_ref()
        .map_or(blob.len() as u64, FilePointer::size);
    Ok((size, pointer))
}

struct SnapshotTreeVisitor<F> {
    path_deque: VecDeque<BString>,
    path: BString,
    visit: F,
    error: Option<CrabError>,
}

impl<F> SnapshotTreeVisitor<F> {
    fn new(visit: F) -> Self {
        Self {
            path_deque: VecDeque::new(),
            path: BString::default(),
            visit,
            error: None,
        }
    }

    fn push_element(&mut self, component: &BStr) {
        if component.is_empty() {
            return;
        }
        if !self.path.is_empty() {
            self.path.push(b'/');
        }
        self.path.extend_from_slice(component);
    }

    fn pop_element(&mut self) {
        if let Some(position) = self.path.rfind_byte(b'/') {
            self.path.resize(position, 0);
        } else {
            self.path.clear();
        }
    }

    fn visit_entry(
        &mut self,
        entry: &gix_object::tree::EntryRef<'_>,
    ) -> std::ops::ControlFlow<(), bool>
    where
        F: FnMut(BString, ObjectId, gix_object::tree::EntryMode) -> Result<()>,
    {
        match (self.visit)(self.path.clone(), entry.oid.to_owned(), entry.mode) {
            Ok(()) => std::ops::ControlFlow::Continue(true),
            Err(error) => {
                self.error = Some(error);
                std::ops::ControlFlow::Break(())
            }
        }
    }
}

impl<F> gix_traverse::tree::Visit for SnapshotTreeVisitor<F>
where
    F: FnMut(BString, ObjectId, gix_object::tree::EntryMode) -> Result<()>,
{
    fn pop_back_tracked_path_and_set_current(&mut self) {
        self.path = self.path_deque.pop_back().unwrap_or_default();
    }

    fn pop_front_tracked_path_and_set_current(&mut self) {
        self.path = self.path_deque.pop_front().unwrap_or_default();
    }

    fn push_back_tracked_path_component(&mut self, component: &BStr) {
        self.push_element(component);
        self.path_deque.push_back(self.path.clone());
    }

    fn push_path_component(&mut self, component: &BStr) {
        self.push_element(component);
    }

    fn pop_path_component(&mut self) {
        self.pop_element();
    }

    fn visit_tree(
        &mut self,
        entry: &gix_object::tree::EntryRef<'_>,
    ) -> gix_traverse::tree::visit::Action {
        self.visit_entry(entry)
    }

    fn visit_nontree(
        &mut self,
        entry: &gix_object::tree::EntryRef<'_>,
    ) -> gix_traverse::tree::visit::Action {
        self.visit_entry(entry)
    }
}

// --- Serialization ---
//
// BaseNode is serialized as a simple binary format:
//   [1 byte: node_type] [4 bytes LE: mode] [8 bytes LE: size]
//   [2 bytes LE: path_len] [path_bytes]
//   [1 byte: has_oid] [if has_oid: 2 bytes LE oid_len, oid_bytes]
//   [1 byte: has_pointer] [if has_pointer: pointer_bytes (serialize())]

fn serialize_base_node(node: &BaseNode) -> Vec<u8> {
    let mut buf = Vec::with_capacity(128);

    // node_type
    buf.push(match node.node_type {
        NodeType::File => 0,
        NodeType::Dir => 1,
        NodeType::Symlink => 2,
    });

    // mode
    buf.extend_from_slice(&node.mode.to_le_bytes());

    // size
    buf.extend_from_slice(&node.size.to_le_bytes());

    // path
    let path_bytes = node.path.as_bytes();
    buf.extend_from_slice(&(path_bytes.len() as u16).to_le_bytes());
    buf.extend_from_slice(path_bytes);

    // object_oid
    match &node.object_oid {
        Some(oid) => {
            buf.push(1);
            let oid_bytes = oid.as_bytes();
            buf.extend_from_slice(&(oid_bytes.len() as u16).to_le_bytes());
            buf.extend_from_slice(oid_bytes);
        }
        None => buf.push(0),
    }

    // pointer
    match &node.pointer {
        Some(ptr) => {
            buf.push(1);
            let ptr_bytes = ptr.serialize();
            buf.extend_from_slice(&(ptr_bytes.len() as u16).to_le_bytes());
            buf.extend_from_slice(&ptr_bytes);
        }
        None => buf.push(0),
    }

    buf
}

fn deserialize_base_node(data: &[u8]) -> Result<BaseNode> {
    let err = || CrabError::CorruptObject {
        path: SNAPSHOT_DB_NAME.into(),
        reason: "truncated BaseNode".into(),
    };

    if data.len() < 13 {
        return Err(err());
    }

    let mut pos = 0;

    // node_type
    let node_type = match data[pos] {
        0 => NodeType::File,
        1 => NodeType::Dir,
        2 => NodeType::Symlink,
        other => {
            return Err(CrabError::CorruptObject {
                path: SNAPSHOT_DB_NAME.into(),
                reason: format!("unknown node_type: {other}"),
            });
        }
    };
    pos += 1;

    // mode
    let mode = u32::from_le_bytes(data[pos..pos + 4].try_into().map_err(|_| err())?);
    pos += 4;

    // size
    let size = u64::from_le_bytes(data[pos..pos + 8].try_into().map_err(|_| err())?);
    pos += 8;

    // path
    if pos + 2 > data.len() {
        return Err(err());
    }
    let path_len = u16::from_le_bytes(data[pos..pos + 2].try_into().map_err(|_| err())?) as usize;
    pos += 2;
    if pos + path_len > data.len() {
        return Err(err());
    }
    let path = std::str::from_utf8(&data[pos..pos + path_len])
        .map_err(|e| CrabError::CorruptObject {
            path: SNAPSHOT_DB_NAME.into(),
            reason: format!("invalid UTF-8 path: {e}"),
        })?
        .to_owned();
    pos += path_len;

    // object_oid
    if pos >= data.len() {
        return Err(err());
    }
    let object_oid = if data[pos] == 1 {
        pos += 1;
        if pos + 2 > data.len() {
            return Err(err());
        }
        let oid_len =
            u16::from_le_bytes(data[pos..pos + 2].try_into().map_err(|_| err())?) as usize;
        pos += 2;
        if pos + oid_len > data.len() {
            return Err(err());
        }
        let oid = std::str::from_utf8(&data[pos..pos + oid_len])
            .map_err(|e| CrabError::CorruptObject {
                path: SNAPSHOT_DB_NAME.into(),
                reason: format!("invalid UTF-8 OID: {e}"),
            })?
            .to_owned();
        pos += oid_len;
        Some(oid)
    } else {
        pos += 1;
        None
    };

    // pointer
    if pos >= data.len() {
        return Err(err());
    }
    let pointer = if data[pos] == 1 {
        pos += 1;
        if pos + 2 > data.len() {
            return Err(err());
        }
        let ptr_len =
            u16::from_le_bytes(data[pos..pos + 2].try_into().map_err(|_| err())?) as usize;
        pos += 2;
        if pos + ptr_len > data.len() {
            return Err(err());
        }
        let ptr = FilePointer::classify(&data[pos..pos + ptr_len])?.ok_or_else(|| {
            CrabError::CorruptObject {
                path: SNAPSHOT_DB_NAME.into(),
                reason: "invalid stored file pointer".into(),
            }
        })?;
        Some(ptr)
    } else {
        None
    };

    Ok(BaseNode {
        path,
        node_type,
        mode,
        object_oid,
        pointer,
        size,
    })
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    reason = "test setup and assertions fail on unexpected errors"
)]
#[path = "snapshot_tests.rs"]
mod tests;
