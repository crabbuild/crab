//! Segment-based staging area for chunks awaiting upload.
//!
//! Canonical layout (v3, with transactional upgrade from released v1):
//! ```text
//! {root}/
//! ├── segments/
//! │   ├── current.seg
//! │   ├── {id:016x}.seg …
//! ├── index.db            `SQLite` WAL mode
//! ├── lockfile
//! ├── push-{id}.inflight
//! └── pin-{id}.inflight
//! ```
//!
//! Chunks are appended to segment files and indexed in `SQLite`. Pre-release
//! layouts are rejected and must be restaged.
//!
//! # Concurrency
//!
//! Three lock layers protect the staging area:
//!
//! 1. **Advisory flock** on `lockfile` — process-level mutual exclusion.
//!    Writers acquire `LOCK_EX` (exclusive); readers acquire `LOCK_SH`
//!    (shared). Multiple readers can coexist, but a writer blocks all
//!    other opens until it drops the lock. Both paths retry with
//!    exponential backoff before giving up.
//!
//! 2. **In-process locks** — the index (`std::sync::Mutex<Index>`) and
//!    writer (`tokio::sync::Mutex<SegmentWriter>`) protect concurrent
//!    access within a single `StagingArea` instance.
//!
//! 3. **Recipe lifetime locks** on ready `pin-{id}.inflight` markers retain
//!    captured recipe ownership without holding `lockfile`. Maintenance checks
//!    the marker's OS lock rather than a namespace-local diagnostic PID.
//!    Reading payload bytes still requires ordinary shared staging admission.
//!
//! The crate-level `#![deny(clippy::await_holding_lock)]` enforces that
//! no `std::sync::Mutex` is held across `.await`. The index
//! (`std::sync::Mutex<Index>`) is always acquired in scoped blocks and
//! dropped before any suspension point. The writer
//! (`tokio::sync::Mutex<SegmentWriter>`) is designed for async and may
//! be held across `.await` (e.g. `spawn_blocking` for seal/fsync).
//! The `ReaderPool` bookkeeping `Mutex` is held only for synchronous
//! `HashMap` lookups, never across `.await`.

mod add_push_plan;
mod coalesced_read;
pub mod config;
pub mod error;
mod file_reader;
mod index;
pub mod metrics;
pub mod multipart_resume;
pub mod push_plan;
mod push_snapshot;
pub mod recipe;
mod recovery;
mod segment;
pub mod shard_replay;
pub mod stats;
pub mod stream;

pub use multipart_resume::{
    AbandonedClaim, AbandonedUpload, ClaimOutcome, CompletedPart, MultipartClaim, MultipartLease,
    MultipartRegistry, MultipartTarget,
};

#[cfg(test)]
#[path = "../tests/unit/prop_compaction_preserves_reads.rs"]
mod prop_compaction_preserves_reads;
#[cfg(test)]
#[path = "../tests/unit/prop_orphan_sweep_idempotence.rs"]
mod prop_orphan_sweep_idempotence;
#[cfg(test)]
#[path = "../tests/unit/prop_torn_tail_recovery.rs"]
mod prop_torn_tail_recovery;

pub use coalesced_read::CoalescedChunkReadPlan;
pub use config::StagingConfig;
pub use error::{Result, StagingError};
pub use file_reader::{StagedFilePin, StagedFileReader};
pub use metrics::StagingMetrics;
pub use push_snapshot::StagingPushSnapshot;
pub use stats::{
    CompactionStats, RetireStats, StagingCleanStats, StagingLifecycleHealth, StagingStats,
    StagingVerifyStats,
};

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use fs4::fs_std::FileExt as LockFileExt;
use tracing::{debug, warn};

use crab_xet::hash::{MerkleHash, compute_data_hash};
use crab_xet::xorb::format::MAX_XORB_SIZE;
use crab_xet::xorb::parser::XorbParser;

use self::index::{
    ExistingChunkWrite, FileChunkLocator, Index, IndexedCoalescedReadGroup, PendingRow,
    PreparedChunkLocator, PreparedXorbPlacementWrite, PreparedXorbWrite, RecipeVerification,
};
use self::segment::{ChunkLocator, PreparedRecord, ReaderPool, SegmentReader, SegmentWriter};

/// Default flush threshold in bytes (256 MiB). When pending bytes exceed
/// this, the current durability boundary is recorded or the segment is sealed.
const FLUSH_THRESHOLD: u64 = 256 * 1024 * 1024;

/// Maximum number of retry attempts when acquiring the exclusive flock.
const FLOCK_MAX_RETRIES: u32 = 5;

/// Base delay between flock retry attempts (doubles each iteration).
const FLOCK_BASE_DELAY: std::time::Duration = std::time::Duration::from_millis(50);

/// Cap on the per-retry sleep in the blocking acquisition path.
///
/// Without a cap, exponential backoff runs away quickly (50ms → 100ms
/// → … → 25.6s at the 10th retry). We cap the sleep at 500ms so a
/// waiter reacts within half a second once the holder releases, even
/// on a long queue.
const FLOCK_BLOCKING_MAX_SLEEP: std::time::Duration = std::time::Duration::from_millis(500);

/// Default wait budget for the blocking flock path used by the clean
/// filter and long-running push pipeline. Sized to cover a full clean
/// pass on a multi-GiB working-tree file at modest disk speeds without
/// giving up. If the holder is still grinding after this, something
/// is genuinely stuck and we'd rather surface an error than silently
/// queue forever.
const FLOCK_BLOCKING_DEFAULT_BUDGET: std::time::Duration = std::time::Duration::from_secs(120);

/// Chunk payloads read per staging verification batch.
const VERIFY_BATCH_CHUNKS: usize = 128;

/// Attempt-unique owner of staged path leases.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StagingBatchId(String);

impl StagingBatchId {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Durable owner for one preparation-wide direct-xorb staging attempt.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AddPreparationId(String);

impl AddPreparationId {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Durable identity for one all-or-nothing Git-index publication attempt.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PublicationIntentId(String);

impl PublicationIntentId {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One staged path expected to become visible in a Git index publication.
#[derive(Debug, Clone)]
pub struct PublicationIntentEntry {
    pub batch_id: StagingBatchId,
    pub path: PathBuf,
    pub expected_pointer_oid: String,
    pub previous_index_state: String,
}

/// Immutable external lease identity for Git-aware maintenance recovery.
#[derive(Debug, Clone)]
pub struct DelegatedPublication {
    pub batch_id: StagingBatchId,
    pub path_bytes: Vec<u8>,
    pub file_hash: MerkleHash,
    pub size: u64,
}

/// Durable unresolved publication state returned for product-layer recovery.
#[derive(Debug, Clone)]
pub struct UnresolvedPublicationIntent {
    pub intent_id: PublicationIntentId,
    pub entries: Vec<UnresolvedPublicationIntentEntry>,
}

/// Exact path/OID evidence required to reconcile one publication entry.
#[derive(Debug, Clone)]
pub struct UnresolvedPublicationIntentEntry {
    pub batch_id: StagingBatchId,
    pub path_bytes: Vec<u8>,
    pub recipe_hash: MerkleHash,
    pub expected_pointer_oid: String,
    pub previous_index_state: String,
}

fn new_staging_owner_id(domain: &[u8]) -> String {
    // Journal ownership must remain distinct across hosts and PID namespaces.
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain);
    hasher.update(uuid::Uuid::now_v7().as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn new_staging_batch_id() -> StagingBatchId {
    StagingBatchId(new_staging_owner_id(b"crab staging batch v1\0"))
}

fn new_publication_intent_id() -> PublicationIntentId {
    PublicationIntentId(new_staging_owner_id(b"crab publication intent v1\0"))
}

fn new_add_preparation_id() -> AddPreparationId {
    let batch = new_staging_batch_id();
    AddPreparationId(batch.0)
}

fn unresolved_publication_intents(
    index: &Mutex<Index>,
) -> Result<Vec<UnresolvedPublicationIntent>> {
    lock_index(index)?
        .unresolved_publication_intents()?
        .into_iter()
        .map(|intent| {
            Ok(UnresolvedPublicationIntent {
                intent_id: PublicationIntentId(intent.intent_id),
                entries: intent
                    .entries
                    .into_iter()
                    .map(|entry| UnresolvedPublicationIntentEntry {
                        batch_id: StagingBatchId(entry.batch_id),
                        path_bytes: entry.path_bytes,
                        recipe_hash: MerkleHash::from(entry.recipe_hash),
                        expected_pointer_oid: entry.expected_pointer_oid,
                        previous_index_state: entry.previous_index_state,
                    })
                    .collect(),
            })
        })
        .collect()
}

fn publish_verified_recipe_owner(
    root: &Path,
    index: &Mutex<Index>,
    owner: &Path,
    recipe: &crate::recipe::FileRecipe,
    display_path: Option<&str>,
) -> Result<StagingBatchId> {
    let batch_id = new_staging_batch_id();
    let file_hash: [u8; 32] = recipe.file_hash().into();
    let result = (|| {
        let guard = lock_index(index)?;
        guard.insert_batch(batch_id.as_str())?;
        guard.insert_file(&file_hash, recipe.file_size())?;
        guard.insert_recipe_lease(
            batch_id.as_str(),
            &staging_path_bytes(owner),
            recipe,
            RecipeVerification::CallerVerified,
        )?;
        if let Some(display_path) = display_path {
            guard.insert_file_path(&file_hash, display_path)?;
        }
        guard.mark_batch_published(batch_id.as_str())
    })();
    if let Err(error) = result.and_then(|unleased| remove_indexed_files(root, index, &unleased)) {
        let unowned = lock_index(index).and_then(|guard| {
            guard.rollback_batch(batch_id.as_str())?;
            guard.has_file_owner(&file_hash).map(|owned| !owned)
        });
        if matches!(unowned, Ok(true)) {
            let _ = remove_indexed_files(root, index, &[file_hash]);
        }
        return Err(error);
    }
    Ok(batch_id)
}

fn preserve_publication_history(
    root: &Path,
    index: &Mutex<Index>,
    intent_id: &PublicationIntentId,
    recipe_hashes: &[MerkleHash],
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(StagingError::Cancelled);
    }
    let intent = unresolved_publication_intents(index)?
        .into_iter()
        .find(|intent| &intent.intent_id == intent_id)
        .ok_or_else(|| StagingError::NotFound {
            path: format!("publication intent {}", intent_id.as_str()),
        })?;
    let members = intent
        .entries
        .iter()
        .map(|entry| entry.recipe_hash)
        .collect::<std::collections::HashSet<_>>();
    let recipes = {
        let guard = lock_index(index)?;
        recipe_hashes
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|hash| {
                if !members.contains(&hash) {
                    return Err(StagingError::StagingCorrupt(
                        "history recipe is not owned by publication intent".to_owned(),
                    ));
                }
                guard.verified_local_recipe(&hash.into())?.ok_or_else(|| {
                    StagingError::StagingCorrupt(
                        "publication history recipe is not verified".to_owned(),
                    )
                })
            })
            .collect::<Result<Vec<_>>>()?
    };
    // Commit every history owner before rollback can remove native leases.
    // An interruption leaves the original intent and its remaining payloads owned.
    for recipe in recipes {
        if cancel.is_cancelled() {
            return Err(StagingError::Cancelled);
        }
        let owner = PathBuf::from(".crab/history").join(recipe.file_hash().hex());
        publish_verified_recipe_owner(root, index, &owner, &recipe, None)?;
    }
    Ok(())
}

#[cfg(unix)]
fn staging_path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn staging_path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().as_bytes().to_vec()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PositionCollisionCheck {
    Required,
    AlreadyRetired,
}

/// Lock acquisition strategy passed into `StagingArea::open_with_lock`
/// and its read-only sibling. Keeps the behavior choice at the public
/// constructor boundary instead of sprinkling branches inside the
/// post-lock initialization code.
#[derive(Debug, Clone, Copy)]
enum LockAcquisition {
    /// Short, bounded retry (legacy behavior). Returns
    /// `StagingLocked` on contention after ~3 seconds.
    NonBlocking,
    /// Block up to the given budget waiting for the holder to
    /// release. Returns `StagingLocked` on budget exhaustion.
    Blocking(std::time::Duration),
}

/// Name of the lockfile inside the staging root.
const LOCKFILE_NAME: &str = "lockfile";

#[derive(Debug, Clone, Copy)]
enum StagingLockKind {
    Exclusive,
    Shared,
}

/// On-disk staging area for chunks awaiting upload.
///
/// All chunk writes go through append-only segment files indexed by
/// `SQLite`. A single `StagingArea` per process per staging root,
/// enforced by an advisory flock on `lockfile`.
pub struct StagingArea {
    root: PathBuf,
    index: Arc<Mutex<Index>>,
    writer: Arc<tokio::sync::Mutex<SegmentWriter>>,
    readers: Arc<ReaderPool>,
    cfg: StagingConfig,
    metrics: Option<Arc<dyn StagingMetrics>>,
    // Held for the lifetime of the struct to keep the advisory lock.
    _lock_file: File,
}

/// Shared push handle to a staging area.
///
/// Acquires a shared (`LOCK_SH`) advisory flock so multiple readers can
/// coexist. No segment writer is opened. Push may atomically write lifecycle
/// metadata (recipe snapshots and retirement) but never appends payload bytes.
pub struct StagingAreaReadOnly {
    root: PathBuf,
    index: Arc<Mutex<Index>>,
    readers: Arc<ReaderPool>,
    metrics: Option<Arc<dyn StagingMetrics>>,
    _lock_file: File,
}

/// Guard marker held while post-push cleanup retires staging rows.
///
/// Dropping the guard removes its marker file. If a process crashes,
/// later pushes prune inflight markers whose recorded PID is dead;
/// `staging clean` still removes all `push-*.inflight` files.
pub struct StagingRetirementGuard {
    path: PathBuf,
}

impl Drop for StagingRetirementGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Read the PID stored in the lockfile, if any.
fn read_lock_holder(root: &Path) -> Option<u32> {
    let lock_path = root.join(LOCKFILE_NAME);
    let mut file = File::open(&lock_path).ok()?;
    let mut buf = String::new();
    file.read_to_string(&mut buf).ok()?;
    buf.trim().parse().ok()
}

const RETIREMENT_MARKER_PREFIX: &str = "retire-";

fn inflight_marker_path(root: &Path, push_id: &str) -> PathBuf {
    root.join(format!("push-{push_id}.inflight"))
}

fn read_pin_marker_path(root: &Path, id: &str) -> PathBuf {
    root.join(format!("pin-{id}.inflight"))
}

fn is_retirement_marker(id: &str) -> bool {
    id.starts_with(RETIREMENT_MARKER_PREFIX)
}

fn retirement_marker_id(push_id: &str) -> String {
    format!("{RETIREMENT_MARKER_PREFIX}{push_id}")
}

struct InflightMarker {
    id: String,
    path: PathBuf,
    read_pin: bool,
}

fn marker_payload(id: &str) -> String {
    format!("pid={}\nid={id}\n", std::process::id())
}

fn write_inflight_marker(root: &Path, id: &str) -> Result<()> {
    let path = inflight_marker_path(root, id);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let tmp_path = root.join(format!(
        ".push-{id}.inflight.tmp-{}-{nonce}",
        std::process::id()
    ));

    let write_result = (|| -> Result<()> {
        let mut file = File::create(&tmp_path)?;
        file.write_all(marker_payload(id).as_bytes())?;
        file.sync_data()?;
        drop(file);
        std::fs::rename(&tmp_path, &path)?;
        if let Ok(dir) = File::open(root) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();

    if write_result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_result?;
    Ok(())
}

fn marker_pid(marker: &InflightMarker) -> Result<Option<u32>> {
    let raw = match std::fs::read_to_string(&marker.path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let payload_id = raw.lines().find_map(|line| line.strip_prefix("id="));
    if payload_id != Some(marker.id.as_str()) {
        return Ok(None);
    }
    Ok(raw
        .lines()
        .find_map(|line| line.strip_prefix("pid=")?.parse().ok()))
}

fn marker_is_active(marker: &InflightMarker) -> Result<bool> {
    if !marker.read_pin {
        return Ok(marker_pid(marker)?.is_some_and(pid_is_alive));
    }
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&marker.path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    match try_flock(&file, StagingLockKind::Exclusive) {
        Ok(()) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(true),
        Err(error) => Err(error.into()),
    }
}

fn list_inflight_markers(root: &Path) -> Result<Vec<InflightMarker>> {
    let mut markers = Vec::new();
    let entries = match std::fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(markers),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let (rest, read_pin) = if let Some(rest) = name.strip_prefix("push-") {
            (rest, false)
        } else if let Some(rest) = name.strip_prefix("pin-") {
            (rest, true)
        } else {
            continue;
        };
        if let Some(id) = rest.strip_suffix(".inflight") {
            markers.push(InflightMarker {
                id: id.to_string(),
                path: entry.path(),
                read_pin,
            });
        }
    }
    Ok(markers)
}

fn list_inflight_ids(root: &Path) -> Result<Vec<String>> {
    Ok(list_inflight_markers(root)?
        .into_iter()
        .map(|marker| marker.id)
        .collect())
}

fn blocking_inflight_ids(root: &Path) -> Result<Vec<String>> {
    Ok(list_inflight_markers(root)?
        .into_iter()
        .filter(|marker| !marker.read_pin)
        .map(|marker| marker.id)
        .collect())
}

fn clear_push_inflight_marker(root: &Path, push_id: &str) -> Result<()> {
    match std::fs::remove_file(inflight_marker_path(root, push_id)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn mark_push_inflight_marker(root: &Path, push_id: &str) -> Result<Vec<String>> {
    write_inflight_marker(root, push_id)?;

    let removed = match prune_stale_inflight_markers(root) {
        Ok(removed) => removed,
        Err(error) => {
            let _ = clear_push_inflight_marker(root, push_id);
            return Err(error);
        }
    };

    let retirement_active = list_inflight_ids(root)?
        .iter()
        .any(|id| is_retirement_marker(id));
    if retirement_active {
        clear_push_inflight_marker(root, push_id)?;
        return Err(StagingError::StagingLocked { holder_pid: None });
    }

    Ok(removed)
}

fn begin_retirement_marker(
    root: &Path,
    push_id: &str,
) -> Result<(Option<StagingRetirementGuard>, Vec<String>)> {
    let removed = prune_stale_inflight_markers(root)?;

    let marker_id = retirement_marker_id(push_id);
    let path = inflight_marker_path(root, &marker_id);
    write_inflight_marker(root, &marker_id)?;

    let has_other_inflight = blocking_inflight_ids(root)?
        .iter()
        .any(|id| id != push_id && !is_retirement_marker(id));

    if has_other_inflight {
        clear_push_inflight_marker(root, &marker_id)?;
        return Ok((None, removed));
    }

    Ok((Some(StagingRetirementGuard { path }), removed))
}

fn prune_stale_inflight_markers(root: &Path) -> Result<Vec<String>> {
    let mut removed = Vec::new();
    for marker in list_inflight_markers(root)? {
        if marker_is_active(&marker)? {
            continue;
        }
        // A capture can atomically move from its broad marker to a ready pin.
        // Only an actual unlink retires the journal; a vanished old name must
        // not discard the still-live pin now holding that identity.
        match std::fs::remove_file(&marker.path) {
            Ok(()) if !is_retirement_marker(&marker.id) => removed.push(marker.id),
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(removed)
}

/// Best-effort lookup of the PID recorded in the staging lockfile.
///
/// Callers outside `crab-staging` use this to surface a
/// `StagingLocked { holder_pid }` error to the user without having to
/// own an open `StagingArea` — e.g. the push pipeline detects that it
/// opened staging read-only and found no data, and wants to tell the
/// user which process to resolve.
///
/// Returns `None` when the lockfile is missing, unreadable, or doesn't
/// contain a valid PID. The PID may also be stale (holder already
/// exited); the caller may use [`pid_is_alive`] to filter.
#[must_use]
pub fn read_lockfile_pid(staging_root: &Path) -> Option<u32> {
    read_lock_holder(staging_root)
}

/// Write the current process PID into the lockfile.
fn write_pid_to_lockfile(file: &mut File) {
    let pid = std::process::id();
    // Truncate and rewrite. Errors are non-fatal — the lock itself is
    // what matters, the PID is purely diagnostic.
    let _ = file.set_len(0);
    let _ = std::io::Seek::seek(file, std::io::SeekFrom::Start(0));
    let _ = file.write_all(pid.to_string().as_bytes());
    let _ = file.flush();
}

/// Check whether a PID is still alive.
#[cfg(unix)]
pub fn pid_is_alive(pid: u32) -> bool {
    // SAFETY: `kill(pid, 0)` checks process existence without sending a
    // signal. The pid is a u32 from the lockfile, cast to i32 for libc.
    #[expect(
        clippy::cast_possible_wrap,
        reason = "PID fits in i32 on all POSIX systems"
    )]
    let rc = unsafe { libc::kill(pid as i32, 0) };
    rc == 0
}

/// Best-effort PID liveness check for platforms without POSIX signals.
#[cfg(not(unix))]
pub fn pid_is_alive(_pid: u32) -> bool {
    true
}

/// Try a single non-blocking flock attempt.
///
/// Returns `Ok(())` on success, `Err(WouldBlock)` if held by another
/// process, or `Err(other)` on unexpected failure.
fn try_flock(file: &File, lock_type: StagingLockKind) -> std::result::Result<(), std::io::Error> {
    let acquired = match lock_type {
        StagingLockKind::Exclusive => LockFileExt::try_lock_exclusive(file),
        StagingLockKind::Shared => LockFileExt::try_lock_shared(file),
    }?;
    if acquired {
        Ok(())
    } else {
        Err(std::io::Error::from(std::io::ErrorKind::WouldBlock))
    }
}

/// Acquire an exclusive advisory flock with retry and exponential backoff.
///
/// Creates the lockfile if it doesn't exist. On success, writes the
/// current PID into the lockfile for diagnostics. Returns the open
/// `File` handle (must be kept alive to hold the lock) or
/// `StagingLocked` if another process still holds it after all retries.
fn acquire_flock_exclusive(root: &Path) -> Result<File> {
    let lock_path = root.join(LOCKFILE_NAME);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)?;

    let mut delay = FLOCK_BASE_DELAY;
    for attempt in 0..=FLOCK_MAX_RETRIES {
        match try_flock(&file, StagingLockKind::Exclusive) {
            Ok(()) => {
                write_pid_to_lockfile(&mut file);
                return Ok(file);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if attempt == FLOCK_MAX_RETRIES {
                    let holder_pid = read_lock_holder(root);
                    return Err(StagingError::StagingLocked { holder_pid });
                }
                debug!(
                    attempt = attempt + 1,
                    max = FLOCK_MAX_RETRIES,
                    delay_ms = delay.as_millis(),
                    "staging lock held, retrying"
                );
                std::thread::sleep(delay);
                delay *= 2;
            }
            Err(e) => return Err(StagingError::Io(e)),
        }
    }
    Err(StagingError::Internal(
        "staging exclusive lock acquisition exhausted unexpectedly".to_owned(),
    ))
}

/// Acquire an exclusive advisory flock, blocking up to `budget` for
/// another holder to release.
///
/// Unlike [`acquire_flock_exclusive`] — which gives up after a short
/// fixed retry budget and returns `StagingLocked` — this variant is
/// intended for workflows that tolerate queueing. It polls
/// non-blockingly (so we never get stuck in a system call that ignores
/// process cancellation) and sleeps between attempts with an
/// exponentially-growing delay capped at
/// [`FLOCK_BLOCKING_MAX_SLEEP`]. When the elapsed time exceeds
/// `budget`, returns [`StagingError::StagingLocked`] with the holder's
/// PID if available.
///
/// The polling + capped-sleep design keeps wake-up latency under half
/// a second once the previous holder releases, which matters for
/// interactive commands that end up in the filter process chain
/// (`git status`, `git add`, IDE integrations).
fn acquire_flock_exclusive_blocking(root: &Path, budget: std::time::Duration) -> Result<File> {
    let lock_path = root.join(LOCKFILE_NAME);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)?;

    let start = std::time::Instant::now();
    let mut delay = FLOCK_BASE_DELAY;
    let mut stale_recovery_attempted = false;
    loop {
        match try_flock(&file, StagingLockKind::Exclusive) {
            Ok(()) => {
                write_pid_to_lockfile(&mut file);
                return Ok(file);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                // If the recorded holder PID is provably dead, recover
                // only when the kernel flock has also become free. The
                // PID text can be stale while a live shared reader still
                // owns the lockfile inode, so the flock is authoritative.
                if !stale_recovery_attempted {
                    stale_recovery_attempted = true;
                    if let Some(recovered) = force_break_stale_lock(root)? {
                        drop(file);
                        warn!("recovered released stale-PID staging lock during blocking open");
                        return Ok(recovered);
                    }
                }
                if start.elapsed() >= budget {
                    let holder_pid = read_lock_holder(root);
                    warn!(
                        ?holder_pid,
                        waited_secs = start.elapsed().as_secs_f64(),
                        budget_secs = budget.as_secs_f64(),
                        "staging lock acquisition timed out; holder is still grinding"
                    );
                    return Err(StagingError::StagingLocked { holder_pid });
                }
                debug!(
                    waited_ms = start.elapsed().as_millis(),
                    budget_ms = budget.as_millis(),
                    delay_ms = delay.as_millis(),
                    "staging lock held, blocking for holder to release"
                );
                std::thread::sleep(delay);
                delay = std::cmp::min(delay * 2, FLOCK_BLOCKING_MAX_SLEEP);
            }
            Err(e) => return Err(StagingError::Io(e)),
        }
    }
}

/// Acquire a shared advisory flock (for read-only access).
///
/// Shared locks coexist with other shared locks but block on exclusive
/// locks. Uses the same retry+backoff strategy as the exclusive path.
///
/// Opens the lockfile read-only when possible. Falls back to read-write
/// if the file doesn't exist yet (creates it), but this is rare — the
/// writer normally creates it first.
fn acquire_flock_shared(root: &Path) -> Result<File> {
    let file = open_shared_lock_file(root)?;

    let mut delay = FLOCK_BASE_DELAY;
    for attempt in 0..=FLOCK_MAX_RETRIES {
        match try_flock(&file, StagingLockKind::Shared) {
            Ok(()) => return Ok(file),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if attempt == FLOCK_MAX_RETRIES {
                    let holder_pid = read_lock_holder(root);
                    return Err(StagingError::StagingLocked { holder_pid });
                }
                debug!(
                    attempt = attempt + 1,
                    max = FLOCK_MAX_RETRIES,
                    delay_ms = delay.as_millis(),
                    "staging lock held (shared attempt), retrying"
                );
                std::thread::sleep(delay);
                delay *= 2;
            }
            Err(e) => return Err(StagingError::Io(e)),
        }
    }
    Err(StagingError::Internal(
        "staging shared lock acquisition exhausted unexpectedly".to_owned(),
    ))
}

/// Acquire a shared advisory flock, blocking up to `budget`.
///
/// Shared-lock siblings to [`acquire_flock_exclusive_blocking`]. Lets
/// push pipelines and other read-only callers queue behind an
/// in-progress clean-filter session that legitimately holds
/// `LOCK_EX`, instead of bouncing off after a 3-second retry budget.
fn acquire_flock_shared_blocking(root: &Path, budget: std::time::Duration) -> Result<File> {
    let lock_path = root.join(LOCKFILE_NAME);
    let mut file = open_shared_lock_file(root)?;

    let start = std::time::Instant::now();
    let mut delay = FLOCK_BASE_DELAY;
    let mut stale_recovery_attempted = false;
    loop {
        match try_flock(&file, StagingLockKind::Shared) {
            Ok(()) => return Ok(file),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                // Self-heal dead-holder lock (see acquire_flock_exclusive_blocking).
                // A stale PID is only recoverable once the flock is free.
                // Shared callers then reopen normally and acquire `LOCK_SH`.
                if !stale_recovery_attempted {
                    stale_recovery_attempted = true;
                    if stale_pid_lock_is_free(root)? {
                        warn!("recovered released stale-PID staging lock during shared open");
                        file = std::fs::OpenOptions::new()
                            .create(true)
                            .truncate(false)
                            .read(true)
                            .write(true)
                            .open(&lock_path)?;
                        continue;
                    }
                }
                if start.elapsed() >= budget {
                    let holder_pid = read_lock_holder(root);
                    warn!(
                        ?holder_pid,
                        waited_secs = start.elapsed().as_secs_f64(),
                        budget_secs = budget.as_secs_f64(),
                        "staging shared-lock acquisition timed out"
                    );
                    return Err(StagingError::StagingLocked { holder_pid });
                }
                debug!(
                    waited_ms = start.elapsed().as_millis(),
                    budget_ms = budget.as_millis(),
                    delay_ms = delay.as_millis(),
                    "staging lock held, blocking shared acquisition"
                );
                std::thread::sleep(delay);
                delay = std::cmp::min(delay * 2, FLOCK_BLOCKING_MAX_SLEEP);
            }
            Err(e) => return Err(StagingError::Io(e)),
        }
    }
}

fn open_shared_lock_file(root: &Path) -> Result<File> {
    let path = root.join(LOCKFILE_NAME);
    // Existing shared opens need no write permission. Only first creation writes.
    match std::fs::OpenOptions::new().read(true).open(&path) {
        Ok(file) => Ok(file),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(path)?)
        }
        Err(error) => Err(error.into()),
    }
}

async fn acquire_file_read_lock(
    root: &Path,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<File> {
    let path = root.to_owned();
    let file = tokio::task::spawn_blocking(move || open_shared_lock_file(&path))
        .await
        .map_err(|error| StagingError::Io(std::io::Error::other(error)))??;
    let started = tokio::time::Instant::now();
    let mut delay = FLOCK_BASE_DELAY;
    loop {
        if cancel.is_cancelled() {
            return Err(StagingError::Cancelled);
        }
        match try_flock(&file, StagingLockKind::Shared) {
            Ok(()) => return Ok(file),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if started.elapsed() >= FLOCK_BLOCKING_DEFAULT_BUDGET {
                    return Err(StagingError::StagingLocked {
                        holder_pid: read_lock_holder(root),
                    });
                }
                // File reads share the existing writer-queue budget, but never
                // block a runtime worker or delay cancellation behind its sleeps.
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(StagingError::Cancelled),
                    () = tokio::time::sleep(delay) => {},
                }
                delay = std::cmp::min(delay * 2, FLOCK_BLOCKING_MAX_SLEEP);
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// Return `true` when the lockfile records a dead PID and the flock is free.
///
/// Used by the blocking shared path, which needs to retry with `LOCK_SH`
/// instead of keeping the temporary exclusive probe. A stale PID alone is
/// not enough: read-only push handles may hold a live shared flock without
/// rewriting the diagnostic PID.
fn stale_pid_lock_is_free(root: &Path) -> Result<bool> {
    let Some(pid) = read_lock_holder(root) else {
        return Ok(false);
    };
    if pid_is_alive(pid) {
        debug!(pid, "staging lock holder alive, not breaking");
        return Ok(false);
    }

    match try_acquire_existing_exclusive(root)? {
        Some(file) => {
            drop(file);
            warn!(
                dead_pid = pid,
                "staging lock was free despite stale PID; retrying acquisition"
            );
            Ok(true)
        }
        None => {
            warn!(
                dead_pid = pid,
                "staging lock PID is stale but the flock is still held; refusing to unlink live lock"
            );
            Ok(false)
        }
    }
}

fn try_acquire_existing_exclusive(root: &Path) -> Result<Option<File>> {
    let lock_path = root.join(LOCKFILE_NAME);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)?;

    match try_flock(&file, StagingLockKind::Exclusive) {
        Ok(()) => {
            write_pid_to_lockfile(&mut file);
            Ok(Some(file))
        }
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(StagingError::Io(e)),
    }
}

/// Force-break a stale lock by checking if the recorded PID is alive.
///
/// If the lockfile contains a PID that is no longer running, we only
/// proceed when the flock itself is already free. Returns `None` if the
/// holder is still alive, no PID is recorded, or the PID is stale but a
/// live process still holds the flock.
///
/// This is intentionally conservative: it only breaks the lock when
/// both the diagnostic PID and the kernel flock agree that there is no
/// live holder.
///
/// # TOCTOU note
///
/// There is a theoretical race between `pid_is_alive` and PID reuse. The
/// kernel flock is authoritative: even if the PID text is stale, we never
/// unlink the lockfile while another file description still holds it.
fn force_break_stale_lock(root: &Path) -> Result<Option<File>> {
    let holder = read_lock_holder(root);
    match holder {
        Some(pid) if !pid_is_alive(pid) => {
            warn!(
                dead_pid = pid,
                "staging lockfile records a dead PID; checking flock before force-open"
            );
            match try_acquire_existing_exclusive(root)? {
                Some(file) => Ok(Some(file)),
                None => {
                    warn!(
                        dead_pid = pid,
                        "staging lock PID is stale but the flock is still held; refusing to unlink live lock"
                    );
                    Ok(None)
                }
            }
        }
        Some(pid) => {
            debug!(
                pid,
                "staging lock holder is still alive, cannot force-break"
            );
            Ok(None)
        }
        None => {
            // No PID in lockfile. This can happen if:
            // 1. The holder acquired the lock but crashed before writing PID.
            // 2. The lockfile was created by an older version without PID support.
            // In either case, check if the lockfile is old enough to be stale.
            let lock_path = root.join(LOCKFILE_NAME);
            let is_stale = std::fs::metadata(&lock_path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > std::time::Duration::from_secs(3600));

            if is_stale {
                warn!("staging lockfile has no PID and is stale; checking flock before force-open");
                match try_acquire_existing_exclusive(root)? {
                    Some(file) => Ok(Some(file)),
                    None => {
                        warn!(
                            "staging lockfile has no PID but the flock is still held; refusing to unlink live lock"
                        );
                        Ok(None)
                    }
                }
            } else {
                debug!("no PID in lockfile and file is recent, cannot determine if lock is stale");
                Ok(None)
            }
        }
    }
}

/// Lock the index `Mutex`, converting a poisoned lock into `StagingError`.
fn lock_index(index: &Mutex<Index>) -> Result<std::sync::MutexGuard<'_, Index>> {
    index
        .lock()
        .map_err(|e| StagingError::Internal(format!("index lock poisoned: {e}")))
}

fn remove_prepared_payload_files(root: &Path, hashes: &[[u8; 32]]) -> Result<()> {
    for hash in hashes {
        let hash = MerkleHash::from(*hash);
        let path = push_plan::prepared_xorb_path(root, &hash);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if let Some(parent) = path.parent() {
            match std::fs::remove_dir(parent) {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

fn remove_indexed_files(
    root: &Path,
    index: &Mutex<Index>,
    file_hashes: &[[u8; 32]],
) -> Result<Vec<RetireStats>> {
    let (retired, payloads) = lock_index(index)?.remove_files(file_hashes)?;
    // SQL ownership commits before filesystem reclamation. A failed unlink
    // leaves only an orphan for the existing sweep, never a missing live body.
    remove_prepared_payload_files(root, &payloads)?;
    Ok(retired)
}

fn sweep_abandoned_prepared_payload_files(root: &Path, index: &Index) -> Result<()> {
    let referenced = index
        .prepared_payload_hashes()?
        .into_iter()
        .map(|hash| push_plan::prepared_xorb_path(root, &MerkleHash::from(hash)))
        .collect::<HashSet<_>>();
    let payload_root = root.join("push-plans").join("payloads");
    let shard_dirs = match std::fs::read_dir(&payload_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for shard in shard_dirs {
        let shard = shard?;
        if !shard.file_type()?.is_dir() {
            return Err(StagingError::StagingCorrupt(format!(
                "prepared payload shard {} is not a directory",
                shard.path().display()
            )));
        }
        for entry in std::fs::read_dir(shard.path())? {
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_file() {
                return Err(StagingError::StagingCorrupt(format!(
                    "prepared payload entry {} is not a file",
                    path.display()
                )));
            }
            if !referenced.contains(&path) {
                std::fs::remove_file(path)?;
            }
        }
        match std::fs::remove_dir(shard.path()) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn sweep_stream_prepared_temps(root: &Path) -> Result<()> {
    let path = root.join("stream-prepared-xorbs");
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn collect_recipe_chunks(
    index: &Mutex<Index>,
    recipe: &crate::recipe::FileRecipe,
) -> Result<Vec<(MerkleHash, u64)>> {
    let capacity = usize::try_from(recipe.chunk_count()).map_err(|_| {
        StagingError::StagingCorrupt("recipe chunk count cannot fit in memory".to_owned())
    })?;
    let mut chunks = Vec::with_capacity(capacity);
    let mut next = 0u64;
    while next < recipe.chunk_count() {
        let page = lock_index(index)?.recipe_page(recipe, next)?;
        chunks.extend(
            page.chunks
                .iter()
                .map(|chunk| (chunk.chunk_hash, chunk.len)),
        );
        next = page.next_occurrence();
    }
    Ok(chunks)
}

fn indexed_recipe_remote_chunk_page(
    index: &Mutex<Index>,
    recipe: &crate::recipe::FileRecipe,
    start_occurrence: u64,
) -> Result<Vec<(MerkleHash, push_plan::ExistingChunkCandidate)>> {
    let end_occurrence = start_occurrence
        .checked_add(crate::recipe::RECIPE_PAGE_ENTRIES as u64)
        .ok_or_else(|| {
            StagingError::StagingCorrupt("remote authority page range overflow".to_owned())
        })?;
    indexed_recipe_remote_chunk_range(index, recipe, start_occurrence, end_occurrence)
}

fn indexed_recipe_remote_chunk_range(
    index: &Mutex<Index>,
    recipe: &crate::recipe::FileRecipe,
    start_occurrence: u64,
    end_occurrence: u64,
) -> Result<Vec<(MerkleHash, push_plan::ExistingChunkCandidate)>> {
    lock_index(index)?
        .recipe_remote_chunk_range(&recipe.hash(), start_occurrence, end_occurrence)?
        .into_iter()
        .map(|existing| {
            Ok((
                MerkleHash::from(existing.chunk_hash),
                push_plan::ExistingChunkCandidate {
                    xorb_ref: crab_xet::xorb::format::XorbRef {
                        xorb_hash: MerkleHash::from(existing.xorb_hash),
                        chunk_index: existing.chunk_index,
                        uncompressed_size: existing.uncompressed_size,
                    },
                    placement_id: existing.placement_id,
                    origin_proof_id: existing.origin_proof_id,
                },
            ))
        })
        .collect()
}

fn authoritative_file_push_plan(
    _root: &Path,
    index: &Mutex<Index>,
    file_hash: &MerkleHash,
) -> Result<Option<push_plan::FilePushPlan>> {
    let fh: [u8; 32] = (*file_hash).into();
    let guard = lock_index(index)?;
    if !guard.file_exists(&fh)? {
        return Ok(None);
    }
    let recipe = guard.published_recipe_for_file(&fh)?;
    drop(guard);
    let Some(recipe) = recipe else {
        return Ok(None);
    };
    let mut plan = push_plan::FilePushPlan::new_verified_recipe(&recipe);
    let prepared = lock_index(index)?.prepared_xorbs_for_recipe(&recipe.hash())?;
    plan.prepared_xorbs = prepared
        .into_iter()
        .map(|stored| push_plan::PlannedXorb {
            hash: MerkleHash::from(stored.xorb_hash).hex(),
            payload_hash: blake3::Hash::from(stored.payload_hash).to_hex().to_string(),
            bytes: stored.bytes,
            upload: true,
            placements: stored
                .placements
                .iter()
                .map(|placement| push_plan::PlannedPlacement {
                    chunk_hash: MerkleHash::from(placement.chunk_hash).hex(),
                    xorb_hash: MerkleHash::from(stored.xorb_hash).hex(),
                    chunk_index: placement.chunk_index,
                    uncompressed_size: placement.uncompressed_size,
                })
                .collect(),
        })
        .collect();

    Ok(Some(plan))
}

fn validate_file_push_plan_matches_recipe(
    plan: &push_plan::FilePushPlan,
    recipe: &crate::recipe::FileRecipe,
) -> Result<MerkleHash> {
    if !plan.staged_chunk_sequence_verified {
        return Err(StagingError::StagingCorrupt(format!(
            "add-time push plan for file {} was not verified against staging",
            plan.file_hash
        )));
    }
    let file_hash = plan.file_hash()?;
    if file_hash != recipe.file_hash()
        || plan.file_size != recipe.file_size()
        || plan.chunk_count != recipe.chunk_count()
        || plan.sequence_hash()? != recipe.sequence_hash()
    {
        return Err(StagingError::StagingCorrupt(format!(
            "add-time push plan for file {} does not match its canonical recipe root",
            file_hash.hex()
        )));
    }
    Ok(file_hash)
}

fn prepared_xorb_index_records(plan: &push_plan::FilePushPlan) -> Result<Vec<PreparedXorbWrite>> {
    let mut records = Vec::with_capacity(plan.prepared_xorbs.len());
    for planned in &plan.prepared_xorbs {
        let xorb_hash = planned.hash()?;
        let xorb_hash_bytes: [u8; 32] = xorb_hash.into();
        let mut covers_file = false;
        let placements = planned
            .placements
            .iter()
            .map(|placement| {
                let placement = placement.to_placement()?;
                if placement.xorb_hash != xorb_hash {
                    return Err(StagingError::StagingCorrupt(format!(
                        "prepared xorb {} contains placement for {}",
                        xorb_hash.hex(),
                        placement.xorb_hash.hex()
                    )));
                }
                covers_file = true;
                Ok(PreparedXorbPlacementWrite {
                    chunk_hash: placement.chunk_hash.into(),
                    chunk_index: placement.chunk_index,
                    uncompressed_size: placement.uncompressed_size,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if !covers_file {
            return Err(StagingError::StagingCorrupt(format!(
                "prepared xorb {} does not cover file {}",
                xorb_hash.hex(),
                plan.file_hash
            )));
        }
        records.push(PreparedXorbWrite {
            xorb_hash: xorb_hash_bytes,
            payload_hash: planned.payload_hash_bytes()?,
            bytes: planned.bytes,
            placements,
        });
    }
    Ok(records)
}

fn existing_chunk_index_records(plan: &push_plan::FilePushPlan) -> Result<Vec<ExistingChunkWrite>> {
    plan.existing
        .iter()
        .map(|existing| {
            let chunk_hash = MerkleHash::from_hex(&existing.chunk_hash).map_err(|error| {
                StagingError::StagingCorrupt(format!(
                    "invalid planned existing chunk hash {}: {error}",
                    existing.chunk_hash
                ))
            })?;
            let candidate = existing.candidate()?;
            Ok(ExistingChunkWrite {
                chunk_hash: chunk_hash.into(),
                xorb_hash: candidate.xorb_ref.xorb_hash.into(),
                chunk_index: candidate.xorb_ref.chunk_index,
                uncompressed_size: candidate.xorb_ref.uncompressed_size,
                placement_id: candidate.placement_id,
                origin_proof_id: candidate.origin_proof_id,
            })
        })
        .collect()
}

fn indexed_prepared_xorb_cache_for_chunks(
    root: &Path,
    index: &Mutex<Index>,
    wanted_chunks: &[(MerkleHash, u64)],
) -> Result<push_plan::PreparedXorbCache> {
    if wanted_chunks.is_empty() {
        return Ok(push_plan::PreparedXorbCache::default());
    }
    let wanted: Vec<[u8; 32]> = wanted_chunks
        .iter()
        .map(|(chunk, _)| (*chunk).into())
        .collect();
    let stored = lock_index(index)?.prepared_xorbs_for_chunks(&wanted)?;
    let mut cache = push_plan::PreparedXorbCache::default();

    for stored_xorb in stored {
        let stored_xorb_hash = MerkleHash::from(stored_xorb.xorb_hash);
        let planned = push_plan::PlannedXorb {
            hash: stored_xorb_hash.hex(),
            payload_hash: blake3::Hash::from(stored_xorb.payload_hash)
                .to_hex()
                .to_string(),
            bytes: stored_xorb.bytes,
            upload: true,
            placements: stored_xorb
                .placements
                .iter()
                .map(|placement| push_plan::PlannedPlacement {
                    chunk_hash: MerkleHash::from(placement.chunk_hash).hex(),
                    xorb_hash: stored_xorb_hash.hex(),
                    chunk_index: placement.chunk_index,
                    uncompressed_size: placement.uncompressed_size,
                })
                .collect(),
        };
        let path = push_plan::prepared_xorb_path(root, &stored_xorb_hash);
        if !push_plan::prepared_xorb_file_matches_cached_plan(
            &path,
            &stored_xorb_hash,
            &stored_xorb_hash,
            &planned,
        ) {
            continue;
        }
        if cache.insert_prepared_xorb(&planned).is_err() {
            continue;
        }
    }

    Ok(cache)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct StagedChunkLocator {
    pub hash: MerkleHash,
    pub size: u64,
    pub locator: ChunkLocator,
}

struct IndexedPreparedXorbStatsRef {
    payload_hash: [u8; 32],
    bytes: u64,
}

fn hash_blob_for_stats(blob: &[u8]) -> Option<[u8; 32]> {
    <[u8; 32]>::try_from(blob).ok()
}

impl From<FileChunkLocator> for StagedChunkLocator {
    fn from(chunk: FileChunkLocator) -> Self {
        Self {
            hash: MerkleHash::from(chunk.chunk_hash),
            size: chunk.size,
            locator: chunk.locator,
        }
    }
}

async fn read_staged_chunks_batch(
    root: &Path,
    index: &Mutex<Index>,
    readers: &ReaderPool,
    metrics: Option<&dyn StagingMetrics>,
    hashes: &[MerkleHash],
) -> Result<Vec<(MerkleHash, Bytes)>> {
    if hashes.is_empty() {
        return Ok(Vec::new());
    }

    let hash_bytes: Vec<[u8; 32]> = hashes.iter().map(|h| <[u8; 32]>::from(*h)).collect();

    let (segment_chunks, segment_positions, prepared_chunks, pinned_groups) = {
        let idx = lock_index(index)?;
        let locators = idx.locate_batch(&hash_bytes)?;
        let prepared_locators = idx.locate_prepared_batch(&hash_bytes)?;
        let mut segment_chunks = Vec::new();
        let mut segment_positions = Vec::new();
        let mut prepared_chunks = Vec::new();
        for (position, ((hash, locator), prepared)) in hashes
            .iter()
            .zip(locators)
            .zip(prepared_locators)
            .enumerate()
        {
            if let Some(locator) = locator {
                segment_positions.push(position);
                segment_chunks.push(StagedChunkLocator {
                    hash: *hash,
                    size: u64::from(locator.length),
                    locator,
                });
            } else if let Some(locator) = prepared {
                prepared_chunks.push((position, *hash, locator));
            } else {
                return Err(StagingError::ChunkNotFound { hash: hash.hex() });
            }
        }
        // Capture file handles before releasing locator ownership. A compact
        // or sweep can unlink the old name, but cannot invalidate these reads.
        let groups = pin_segment_read_groups(readers, &segment_chunks)?;
        (segment_chunks, segment_positions, prepared_chunks, groups)
    };

    let mut out = vec![None; hashes.len()];
    for (position, (_, data)) in segment_positions
        .into_iter()
        .zip(read_located_staged_chunks_batch(pinned_groups, metrics, &segment_chunks).await?)
    {
        out[position] = Some(data);
    }
    for (position, data) in
        read_prepared_staged_chunks_batch(root, metrics, &prepared_chunks).await?
    {
        out[position] = Some(data);
    }

    hashes
        .iter()
        .zip(out)
        .map(|(hash, data)| {
            data.map(|data| (*hash, data)).ok_or_else(|| {
                StagingError::Internal("staging batch read slot unfilled".to_owned())
            })
        })
        .collect()
}

type PreparedXorbIdentity = ([u8; 32], [u8; 32], u64);

fn load_prepared_source(file: File, identity: PreparedXorbIdentity) -> Result<XorbParser> {
    let (xorb_hash, payload_hash, expected_bytes) = identity;
    if expected_bytes > MAX_XORB_SIZE as u64 {
        return Err(StagingError::StagingCorrupt(format!(
            "prepared xorb {} declares {expected_bytes} bytes above the {MAX_XORB_SIZE}-byte format bound",
            MerkleHash::from(xorb_hash).hex()
        )));
    }
    let file_bytes = file.metadata()?.len();
    if file_bytes != expected_bytes {
        return Err(StagingError::StagingCorrupt(format!(
            "prepared xorb {} payload changed: expected {expected_bytes} bytes, found {file_bytes} bytes",
            MerkleHash::from(xorb_hash).hex()
        )));
    }
    let capacity = usize::try_from(expected_bytes).map_err(|_| {
        StagingError::StagingCorrupt(format!(
            "prepared xorb {} size does not fit memory",
            MerkleHash::from(xorb_hash).hex()
        ))
    })?;
    let mut payload = Vec::with_capacity(capacity);
    file.take(expected_bytes.saturating_add(1))
        .read_to_end(&mut payload)?;
    let payload = Bytes::from(payload);
    let actual_payload_hash = blake3::hash(&payload);
    let size_matches = u64::try_from(payload.len()) == Ok(expected_bytes);
    let hash_matches = *actual_payload_hash.as_bytes() == payload_hash;
    if !size_matches || !hash_matches {
        return Err(StagingError::StagingCorrupt(format!(
            "prepared xorb {} payload changed: expected {} bytes/{}, found {} bytes/{} (size_matches={size_matches}, hash_matches={hash_matches})",
            MerkleHash::from(xorb_hash).hex(),
            expected_bytes,
            MerkleHash::from(payload_hash).hex(),
            payload.len(),
            actual_payload_hash.to_hex()
        )));
    }
    let parser = XorbParser::parse(payload)?;
    if parser.hash() != MerkleHash::from(xorb_hash) {
        return Err(StagingError::StagingCorrupt(format!(
            "prepared xorb {} metadata hash changed",
            MerkleHash::from(xorb_hash).hex()
        )));
    }
    parser.verify_payload_digest()?;

    Ok(parser)
}

fn decode_prepared_chunk(
    parser: &XorbParser,
    expected_hash: MerkleHash,
    chunk_index: u32,
    expected_size: u32,
) -> Result<Bytes> {
    let chunk = parser.get_chunk(chunk_index)?;
    if chunk.hash != expected_hash || chunk.data.len() != expected_size as usize {
        return Err(StagingError::StagingCorrupt(format!(
            "prepared xorb chunk {} does not match its indexed placement",
            expected_hash.hex()
        )));
    }
    // Raw chunks can share the encoded body. Detach each result so a consumed
    // batch cannot retain old source bodies while the caller packs another one.
    Ok(Bytes::copy_from_slice(&chunk.data))
}

async fn read_prepared_staged_chunks_batch(
    root: &Path,
    metrics: Option<&dyn StagingMetrics>,
    chunks: &[(usize, MerkleHash, PreparedChunkLocator)],
) -> Result<Vec<(usize, Bytes)>> {
    let mut by_xorb = HashMap::<PreparedXorbIdentity, Vec<(usize, MerkleHash, u32, u32)>>::new();
    for (position, hash, locator) in chunks {
        by_xorb
            .entry((locator.xorb_hash, locator.payload_hash, locator.xorb_bytes))
            .or_default()
            .push((*position, *hash, locator.chunk_index, locator.size));
    }

    let mut sources = by_xorb.into_iter().collect::<Vec<_>>();
    sources.sort_by_key(|(identity, _)| *identity);
    let mut out = Vec::with_capacity(chunks.len());
    for ((xorb_hash, payload_hash, expected_bytes), wanted) in sources {
        let path = push_plan::prepared_xorb_path(root, &MerkleHash::from(xorb_hash));
        if let Some(metrics) = metrics {
            metrics.inc_prepared_source_xorb_open();
            metrics.prepared_source_reader_started();
        }
        let task = tokio::task::spawn_blocking(move || {
            if expected_bytes > MAX_XORB_SIZE as u64 {
                return Err(StagingError::StagingCorrupt(format!(
                    "prepared xorb {} declares {expected_bytes} bytes above the {MAX_XORB_SIZE}-byte format bound",
                    MerkleHash::from(xorb_hash).hex()
                )));
            }
            let parser = load_prepared_source(
                File::open(&path)?,
                (xorb_hash, payload_hash, expected_bytes),
            )?;

            let mut decoded = Vec::with_capacity(wanted.len());
            for (position, expected_hash, chunk_index, expected_size) in wanted {
                decoded.push((
                    position,
                    decode_prepared_chunk(&parser, expected_hash, chunk_index, expected_size)?,
                ));
            }
            Ok::<_, StagingError>((expected_bytes, decoded))
        });
        let result = task
            .await
            .map_err(|error| StagingError::Internal(format!("prepared xorb read join: {error}")));
        if let Some(metrics) = metrics {
            metrics.prepared_source_reader_finished();
        }
        let (read, mut decoded) = result??;
        if let Some(metrics) = metrics {
            metrics.add_staging_bytes_read(read);
            metrics.add_prepared_source_xorb_bytes_read(read);
        }
        out.append(&mut decoded);
    }
    Ok(out)
}

async fn verify_pending_recipe_payload(
    root: &Path,
    index: &Mutex<Index>,
    readers: &ReaderPool,
    recipe: &crate::recipe::FileRecipe,
) -> Result<()> {
    let mut hasher = blake3::Hasher::new();
    let mut bytes_checked = 0u64;
    let mut next_occurrence = 0u64;
    while next_occurrence < recipe.chunk_count() {
        let page = lock_index(index)?.recipe_page(recipe, next_occurrence)?;
        for batch in page.chunks.chunks(VERIFY_BATCH_CHUNKS) {
            let hashes = batch.iter().map(|span| span.chunk_hash).collect::<Vec<_>>();
            let payloads = read_staged_chunks_batch(root, index, readers, None, &hashes).await?;
            for (span, (actual_hash, data)) in batch.iter().zip(payloads) {
                if actual_hash != span.chunk_hash {
                    return Err(StagingError::StagingCorrupt(
                        "unverified recipe returned a different chunk hash".to_owned(),
                    ));
                }
                let size = u64::try_from(data.len()).map_err(|_| {
                    StagingError::StagingCorrupt(
                        "staged chunk size cannot be represented".to_owned(),
                    )
                })?;
                if size != span.len {
                    return Err(StagingError::StagingCorrupt(format!(
                        "unverified chunk {} has {size} bytes, recipe requires {}",
                        span.chunk_hash.hex(),
                        span.len
                    )));
                }
                bytes_checked = bytes_checked.checked_add(size).ok_or_else(|| {
                    StagingError::StagingCorrupt("staged recipe size overflow".to_owned())
                })?;
                hasher.update(&data);
            }
        }
        next_occurrence = page.next_occurrence();
    }
    if bytes_checked != recipe.file_size() {
        return Err(StagingError::StagingCorrupt(format!(
            "unverified recipe covers {bytes_checked} bytes, expected {}",
            recipe.file_size()
        )));
    }
    let actual = MerkleHash::from(*hasher.finalize().as_bytes());
    if actual != recipe.file_hash() {
        return Err(StagingError::StagingCorrupt(format!(
            "unverified recipe {} reconstructs to {}",
            recipe.file_hash().hex(),
            actual.hex()
        )));
    }
    Ok(())
}

fn recipe_payload_error_is_corruption(error: &StagingError) -> bool {
    match error {
        StagingError::StagingCorrupt(_)
        | StagingError::ChunkNotFound { .. }
        | StagingError::NotFound { .. }
        | StagingError::HashMismatch { .. }
        | StagingError::CrcMismatch { .. }
        | StagingError::Xet(_) => true,
        StagingError::Io(error) => error.kind() == std::io::ErrorKind::NotFound,
        StagingError::Configuration { .. }
        | StagingError::ShardReplayCorrupt { .. }
        | StagingError::StagingLocked { .. }
        | StagingError::Cancelled
        | StagingError::FileChangedDuringStaging { .. }
        | StagingError::Internal(_) => false,
    }
}

async fn complete_recipe_payload_validation(
    root: &Path,
    index: &Mutex<Index>,
    readers: &ReaderPool,
) -> Result<()> {
    let pending = lock_index(index)?.recipe_payload_validation_pending()?;
    if !pending {
        return Ok(());
    }
    let recipe_hashes = lock_index(index)?.pending_recipe_hashes()?;
    for recipe_hash in recipe_hashes {
        let recipe = match lock_index(index)?.pending_recipe(&recipe_hash) {
            Ok(recipe) => recipe,
            Err(error) if recipe_payload_error_is_corruption(&error) => {
                lock_index(index)?.quarantine_pending_recipe(&recipe_hash, &error.to_string())?;
                warn!(
                    recipe_hash = %MerkleHash::from(recipe_hash).hex(),
                    error = %error,
                    "quarantined structurally corrupt unverified recipe without deleting payload bytes"
                );
                continue;
            }
            Err(error) => return Err(error),
        };
        if let Err(error) = verify_pending_recipe_payload(root, index, readers, &recipe).await {
            if !recipe_payload_error_is_corruption(&error) {
                return Err(error);
            }
            lock_index(index)?.quarantine_pending_recipe(&recipe_hash, &error.to_string())?;
            warn!(
                recipe_hash = %MerkleHash::from(recipe_hash).hex(),
                file_hash = %recipe.file_hash().hex(),
                error = %error,
                "quarantined corrupt unverified recipe without deleting payload bytes"
            );
            continue;
        }
        lock_index(index)?.mark_recipe_verified(&recipe_hash)?;
    }
    lock_index(index)?.finish_recipe_payload_validation()
}

type SegmentReadGroup = (SegmentReader, Vec<(usize, u64, u32)>);

fn pin_segment_read_groups(
    readers: &ReaderPool,
    chunks: &[StagedChunkLocator],
) -> Result<Vec<SegmentReadGroup>> {
    let mut by_segment: HashMap<u64, Vec<(usize, u64, u32)>> = HashMap::new();
    for (i, chunk) in chunks.iter().enumerate() {
        let loc = chunk.locator;
        by_segment
            .entry(loc.segment_id)
            .or_default()
            .push((i, loc.offset, loc.length));
    }
    for group in by_segment.values_mut() {
        group.sort_by_key(|&(_, offset, _)| offset);
    }

    by_segment
        .into_iter()
        .map(|(segment_id, group)| Ok((readers.get(segment_id)?, group)))
        .collect()
}

async fn read_located_staged_chunks_batch(
    groups: Vec<SegmentReadGroup>,
    metrics: Option<&dyn StagingMetrics>,
    chunks: &[StagedChunkLocator],
) -> Result<Vec<(MerkleHash, Bytes)>> {
    let mut out: Vec<Option<Bytes>> = (0..chunks.len()).map(|_| None).collect();
    let mut tasks = Vec::with_capacity(groups.len());
    for (reader, group) in groups {
        tasks.push(tokio::task::spawn_blocking(move || {
            reader.read_many_sorted(&group)
        }));
    }

    let mut total_bytes_read: u64 = 0;
    for task in tasks {
        let results = task
            .await
            .map_err(|e| StagingError::Internal(format!("pread batch join: {e}")))??;
        for (i, data) in results {
            total_bytes_read += data.len() as u64;
            out[i] = Some(data);
        }
    }

    if let Some(m) = metrics {
        m.add_staging_bytes_read(total_bytes_read);
    }

    let mut result = Vec::with_capacity(chunks.len());
    for (i, slot) in out.into_iter().enumerate() {
        let data = slot.ok_or_else(|| StagingError::Internal("batch read slot unfilled".into()))?;
        let expected = chunks[i];
        if data.len() as u64 != expected.size {
            return Err(StagingError::StagingCorrupt(format!(
                "chunk {} size mismatch while reading staging: locator has {} bytes, segment has {} bytes",
                expected.hash.hex(),
                expected.size,
                data.len()
            )));
        }
        let actual_hash = compute_data_hash(&data);
        if actual_hash != expected.hash {
            return Err(StagingError::HashMismatch {
                requested: expected.hash.hex(),
                actual: actual_hash.hex(),
            });
        }
        result.push((expected.hash, data));
    }

    Ok(result)
}

fn staging_chunk_index(chunk_index_offset: u64, batch_index: usize) -> Result<i64> {
    let batch_index = u64::try_from(batch_index).map_err(|_| {
        StagingError::StagingCorrupt(format!(
            "staging batch position {batch_index} cannot be represented"
        ))
    })?;
    let chunk_index = chunk_index_offset.checked_add(batch_index).ok_or_else(|| {
        StagingError::StagingCorrupt(format!(
            "staging chunk index overflow at offset {chunk_index_offset}"
        ))
    })?;
    let chunk_index = u32::try_from(chunk_index).map_err(|_| {
        StagingError::StagingCorrupt(format!(
            "staging chunk index {chunk_index} exceeds shard format limit {}",
            u32::MAX
        ))
    })?;
    Ok(i64::from(chunk_index))
}

#[expect(
    clippy::too_many_arguments,
    reason = "the blocking writer boundary receives explicit ownership and durability state"
)]
fn stage_owned_chunks_batch_blocking(
    root: &Path,
    index: &Arc<Mutex<Index>>,
    writer: &Arc<tokio::sync::Mutex<SegmentWriter>>,
    cfg: &StagingConfig,
    metrics: Option<&dyn StagingMetrics>,
    chunks: &[(MerkleHash, Bytes)],
    file_hash: [u8; 32],
    chunk_index_offset: u64,
    position_collision_check: PositionCollisionCheck,
) -> Result<()> {
    let hashes: Vec<(usize, [u8; 32])> = chunks
        .iter()
        .enumerate()
        .map(|(index, (hash, _))| (index, (*hash).into()))
        .collect();
    let (existing, new_chunk_indices) = lock_index(index)?.batch_dedup_check(&hashes)?;

    let existing_refs = existing
        .into_iter()
        .map(|(index, chunk_hash, locator)| {
            Ok(PendingRow {
                chunk_hash,
                file_hash,
                chunk_index: staging_chunk_index(chunk_index_offset, index)?,
                size: i64::from(locator.length),
                segment_id: locator.segment_id,
                segment_offset: locator.offset,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    if !existing_refs.is_empty() {
        lock_index(index)?.insert_pending(&existing_refs)?;
    }
    if new_chunk_indices.is_empty() {
        return Ok(());
    }

    let new_chunk_positions = new_chunk_indices
        .iter()
        .map(|&index| staging_chunk_index(chunk_index_offset, index))
        .collect::<Result<Vec<_>>>()?;
    if position_collision_check == PositionCollisionCheck::Required
        && let Some(chunk_index) =
            lock_index(index)?.first_pending_position_for_file(&file_hash, &new_chunk_positions)?
    {
        return Err(StagingError::StagingCorrupt(format!(
            "pending chunk collision at chunk_index {chunk_index}: retire stale rows before re-stage"
        )));
    }

    let mut first_new_index_by_hash = HashMap::with_capacity(new_chunk_indices.len());
    let mut unique_new_indices = Vec::with_capacity(new_chunk_indices.len());
    let mut duplicate_new_refs = Vec::new();
    for index in new_chunk_indices {
        let hash: [u8; 32] = chunks[index].0.into();
        if let Some(&first_index) = first_new_index_by_hash.get(&hash) {
            duplicate_new_refs.push((index, first_index));
        } else {
            first_new_index_by_hash.insert(hash, index);
            unique_new_indices.push(index);
        }
    }

    let prepared_records = unique_new_indices
        .iter()
        .map(|&index| PreparedRecord::new(chunks[index].1.as_ref()))
        .collect::<Result<Vec<_>>>()?;
    let mut pending_rows = Vec::with_capacity(
        unique_new_indices
            .len()
            .saturating_add(duplicate_new_refs.len()),
    );
    let mut locator_by_new_index = HashMap::with_capacity(unique_new_indices.len());
    let mut total_bytes_written = 0u64;
    let mut writer = writer.blocking_lock();
    let mut record_cursor = 0usize;
    while record_cursor < prepared_records.len() {
        if writer.should_seal() {
            if !pending_rows.is_empty() {
                lock_index(index)?.insert_pending(&pending_rows)?;
                pending_rows.clear();
            }
            seal_current_segment_blocking(root, index, cfg, metrics, &mut writer)?;
        }

        let locators = writer.append_prepared_until_soft_cap(&prepared_records[record_cursor..])?;
        let appended = locators.len();
        for (relative_index, locator) in locators.into_iter().enumerate() {
            let index_in_batch = unique_new_indices[record_cursor + relative_index];
            locator_by_new_index.insert(index_in_batch, locator);
            total_bytes_written = total_bytes_written
                .checked_add(u64::from(locator.length) + 8)
                .ok_or_else(|| {
                    StagingError::StagingCorrupt("staging batch byte count overflow".to_owned())
                })?;
            pending_rows.push(PendingRow {
                chunk_hash: chunks[index_in_batch].0.into(),
                file_hash,
                chunk_index: staging_chunk_index(chunk_index_offset, index_in_batch)?,
                size: i64::from(locator.length),
                segment_id: locator.segment_id,
                segment_offset: locator.offset,
            });
        }
        record_cursor += appended;
    }

    for (index_in_batch, first_index) in duplicate_new_refs {
        let locator = locator_by_new_index.get(&first_index).ok_or_else(|| {
            StagingError::Internal("staging batch duplicate missing first locator".to_owned())
        })?;
        pending_rows.push(PendingRow {
            chunk_hash: chunks[index_in_batch].0.into(),
            file_hash,
            chunk_index: staging_chunk_index(chunk_index_offset, index_in_batch)?,
            size: i64::from(locator.length),
            segment_id: locator.segment_id,
            segment_offset: locator.offset,
        });
    }
    if !pending_rows.is_empty() {
        lock_index(index)?.insert_pending(&pending_rows)?;
    }
    if let Some(metrics) = metrics {
        metrics.add_staging_bytes_written(total_bytes_written);
    }

    if writer.pending_bytes() >= FLUSH_THRESHOLD {
        if writer.should_seal() {
            seal_current_segment_blocking(root, index, cfg, metrics, &mut writer)?;
        } else {
            let segment_id = writer.segment_id();
            let write_offset = writer.write_offset();
            writer.file.sync_data()?;
            writer.reset_pending();
            if let Some(metrics) = metrics {
                metrics.inc_staging_fsyncs();
            }
            lock_index(index)?.flush_pending(segment_id, write_offset)?;
        }
    }

    Ok(())
}

fn seal_current_segment_blocking(
    root: &Path,
    index: &Arc<Mutex<Index>>,
    cfg: &StagingConfig,
    metrics: Option<&dyn StagingMetrics>,
    writer: &mut SegmentWriter,
) -> Result<()> {
    let segments_dir = root.join("segments");
    let old_id = writer.segment_id();
    let old_size = writer.write_offset();
    let old_writer = std::mem::replace(
        writer,
        SegmentWriter::new(
            &segments_dir,
            0,
            cfg.segment_target_bytes,
            cfg.segment_hard_cap_bytes,
        )?,
    );
    old_writer.seal(&segments_dir)?;
    if let Some(metrics) = metrics {
        metrics.inc_staging_segments_sealed();
        metrics.inc_staging_fsyncs();
    }

    let new_id = {
        let index = lock_index(index)?;
        let flushed = index.flush_pending(old_id, old_size)?;
        index.seal_segment(old_id, old_size)?;
        debug!(
            segment_id = old_id,
            bytes = old_size,
            chunks = flushed,
            "sealed"
        );
        let new_id = index.allocate_segment_id()?;
        index.register_current_segment(new_id)?;
        new_id
    };
    *writer = SegmentWriter::new(
        &segments_dir,
        new_id,
        cfg.segment_target_bytes,
        cfg.segment_hard_cap_bytes,
    )?;
    Ok(())
}

impl StagingArea {
    /// Open or create a staging area at the given root path.
    ///
    /// Acquires an advisory flock, validates the canonical schema, performs
    /// crash recovery, and opens the current segment for writing.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::StagingLocked`] if another process holds
    /// the lock, [`StagingError::StagingCorrupt`] if the on-disk layout
    /// is invalid, or [`StagingError::Io`] on filesystem failure.
    pub async fn open(root: PathBuf) -> Result<Self> {
        let staging = tokio::task::spawn_blocking(move || {
            Self::open_with_lock(root, LockAcquisition::NonBlocking)
        })
        .await
        .map_err(|source| StagingError::Io(std::io::Error::other(source)))??;
        complete_recipe_payload_validation(&staging.root, &staging.index, &staging.readers).await?;
        Ok(staging)
    }

    /// Open the staging area, blocking up to `budget` for another
    /// holder to release the exclusive lock.
    ///
    /// Callers that tolerate queueing — notably the clean filter
    /// invoked by `git status` / `git add`, where parallel git
    /// invocations would otherwise fail with `StagingLocked` — use
    /// this variant so concurrent filter-processes serialize cleanly
    /// instead of racing on `LOCK_NB`.
    ///
    /// When `budget` elapses without acquiring the lock, returns
    /// [`StagingError::StagingLocked`] with the holder's PID (if any),
    /// identical to the non-blocking path — so error handling is
    /// uniform.
    pub async fn open_blocking(root: PathBuf, budget: std::time::Duration) -> Result<Self> {
        let staging = Self::open_with_lock(root, LockAcquisition::Blocking(budget))?;
        complete_recipe_payload_validation(&staging.root, &staging.index, &staging.readers).await?;
        Ok(staging)
    }

    /// Open the staging area with the default blocking budget
    /// (currently 120 seconds).
    ///
    /// Convenience wrapper for call sites that want the blocking
    /// behavior but don't need to customize the budget.
    pub async fn open_blocking_default(root: PathBuf) -> Result<Self> {
        let staging = Self::open_with_lock(
            root,
            LockAcquisition::Blocking(FLOCK_BLOCKING_DEFAULT_BUDGET),
        )?;
        complete_recipe_payload_validation(&staging.root, &staging.index, &staging.readers).await?;
        Ok(staging)
    }

    /// Shared implementation for `open` and `open_blocking`. Rejects the
    /// retired per-chunk layout, acquires the lock per `acq`, and performs the
    /// standard post-lock initialization (index, recovery, segment).
    fn open_with_lock(root: PathBuf, acq: LockAcquisition) -> Result<Self> {
        let cfg = StagingConfig::default();
        cfg.validate()?;

        std::fs::create_dir_all(&root)?;

        // A `chunks/` directory belongs to a retired pre-release layout.
        if root.join("chunks").exists() {
            return Err(StagingError::StagingCorrupt(
                "retired per-chunk layout detected (chunks/ directory exists); \
                 delete the staging root and retry"
                    .into(),
            ));
        }

        let lock_file = match acq {
            LockAcquisition::NonBlocking => acquire_flock_exclusive(&root)?,
            LockAcquisition::Blocking(budget) => acquire_flock_exclusive_blocking(&root, budget)?,
        };

        Self::open_with_acquired_lock(root, cfg, lock_file)
    }

    fn open_with_acquired_lock(root: PathBuf, cfg: StagingConfig, lock_file: File) -> Result<Self> {
        let db_path = root.join("index.db");
        let index = Index::open(&db_path)?;
        let abandoned_payloads = index.abort_all_add_preparations()?;
        remove_prepared_payload_files(&root, &abandoned_payloads)?;
        sweep_abandoned_prepared_payload_files(&root, &index)?;
        sweep_stream_prepared_temps(&root)?;

        let segments_dir = root.join("segments");
        std::fs::create_dir_all(&segments_dir)?;

        // Run crash recovery: verify sealed segments, truncate current
        // segment to last committed offset, clean orphan temps.
        let recovered = recovery::recover(&root, &index)?;

        // Reuse the recovered current segment or allocate a fresh one.
        let writer = if let Some(rec) = recovered {
            SegmentWriter::open_recovered(
                &segments_dir,
                rec.segment_id,
                rec.write_offset,
                cfg.segment_target_bytes,
                cfg.segment_hard_cap_bytes,
            )?
        } else {
            let segment_id = index.allocate_segment_id()?;
            index.register_current_segment(segment_id)?;
            SegmentWriter::new(
                &segments_dir,
                segment_id,
                cfg.segment_target_bytes,
                cfg.segment_hard_cap_bytes,
            )?
        };

        let readers = ReaderPool::new(segments_dir, cfg.fd_pool_size);

        debug!(root = %root.display(), segment_id = writer.segment_id(), "staging area opened");

        Ok(Self {
            root,
            index: Arc::new(Mutex::new(index)),
            writer: Arc::new(tokio::sync::Mutex::new(writer)),
            readers: Arc::new(readers),
            cfg,
            metrics: None,
            _lock_file: lock_file,
        })
    }

    /// Open the staging area, force-breaking a stale lock if the holder
    /// process is dead.
    ///
    /// First attempts a normal exclusive open. If that fails with
    /// `StagingLocked`, checks whether the recorded PID is still alive.
    /// If the holder is dead, removes the lockfile and retries.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::StagingLocked`] if the holder is still
    /// alive or no PID is recorded (cannot determine staleness).
    pub async fn open_force(root: PathBuf) -> Result<Self> {
        match Self::open(root.clone()).await {
            Ok(sa) => Ok(sa),
            Err(StagingError::StagingLocked { .. }) => {
                if let Some(lock_file) = force_break_stale_lock(&root)? {
                    let cfg = StagingConfig::default();
                    cfg.validate()?;
                    let staging = Self::open_with_acquired_lock(root, cfg, lock_file)?;
                    complete_recipe_payload_validation(
                        &staging.root,
                        &staging.index,
                        &staging.readers,
                    )
                    .await?;
                    Ok(staging)
                } else {
                    let holder_pid = read_lock_holder(&root);
                    Err(StagingError::StagingLocked { holder_pid })
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Stage a batch of chunks for a file in a single pass.
    ///
    /// This is the high-performance path for `git add`. Instead of
    /// acquiring locks per-chunk, it:
    /// 1. Batch dedup check — one index lock, one pass over all hashes
    /// 2. Batch segment append — one writer lock for all new chunks
    /// 3. Batch SQLite insert — one transaction for all pending rows
    /// 4. One flush check at the end
    ///
    /// The file must already exist in the `files` table (via
    /// [`Self::pre_register_file`]).
    ///
    /// # Cancel safety
    ///
    /// If dropped before the SQLite insert commits, recovery truncates
    /// unreferenced segment bytes. If dropped after the insert but
    /// before flush, recovery discards pending rows and truncates the
    /// segment to the last committed offset. Either the locator row and
    /// bytes survive together, or neither is visible after recovery.
    ///
    /// Stage a batch of chunks under `file_hash`, starting at
    /// `chunk_index_offset`.
    ///
    /// Clean filter callers invoke this multiple times per file, once
    /// per CDC-output batch. Each call's chunks are assigned
    /// `chunk_index = offset + i`, so consecutive batches produce
    /// non-overlapping `(file_hash, chunk_index)` keys. A conflicting
    /// pending row is corruption, not a dedup hit.
    ///
    /// Pass `0` for the first batch of a file and the running chunk
    /// count for subsequent batches. The batch insert is atomic.
    pub async fn stage_chunks_batch(
        &self,
        chunks: &[(&MerkleHash, &[u8])],
        file_hash: &MerkleHash,
        chunk_index_offset: u64,
    ) -> Result<()> {
        let chunks = chunks
            .iter()
            .map(|(hash, data)| (**hash, Bytes::copy_from_slice(data)))
            .collect();
        self.stage_owned_chunks_batch_with_position_check(
            chunks,
            file_hash,
            chunk_index_offset,
            PositionCollisionCheck::Required,
        )
        .await
    }

    /// Stage a batch for a file whose stale chunk rows were already retired.
    ///
    /// Use only when the caller has just called [`Self::retire_file`] for this
    /// `file_hash` and owns the non-overlapping chunk positions for the
    /// current staging pass. The pending insert still rejects conflicting
    /// positions, but this skips the extra pre-append position probe on
    /// the trusted hot path.
    pub async fn stage_chunks_batch_for_retired_file(
        &self,
        chunks: &[(&MerkleHash, &[u8])],
        file_hash: &MerkleHash,
        chunk_index_offset: u64,
    ) -> Result<()> {
        let chunks = chunks
            .iter()
            .map(|(hash, data)| (**hash, Bytes::copy_from_slice(data)))
            .collect();
        self.stage_owned_chunks_batch_with_position_check(
            chunks,
            file_hash,
            chunk_index_offset,
            PositionCollisionCheck::AlreadyRetired,
        )
        .await
    }

    async fn stage_owned_chunks_batch_for_retired_file(
        &self,
        chunks: Vec<(MerkleHash, Bytes)>,
        file_hash: &MerkleHash,
        chunk_index_offset: u64,
    ) -> Result<()> {
        self.stage_owned_chunks_batch_with_position_check(
            chunks,
            file_hash,
            chunk_index_offset,
            PositionCollisionCheck::AlreadyRetired,
        )
        .await
    }

    async fn stage_owned_chunks_batch_with_position_check(
        &self,
        chunks: Vec<(MerkleHash, Bytes)>,
        file_hash: &MerkleHash,
        chunk_index_offset: u64,
        position_collision_check: PositionCollisionCheck,
    ) -> Result<()> {
        if chunks.is_empty() {
            return Ok(());
        }

        staging_chunk_index(chunk_index_offset, chunks.len() - 1)?;
        let root = self.root.clone();
        let index = Arc::clone(&self.index);
        let writer = Arc::clone(&self.writer);
        let cfg = self.cfg.clone();
        let metrics = self.metrics.clone();
        let file_hash: [u8; 32] = (*file_hash).into();
        tokio::task::spawn_blocking(move || {
            stage_owned_chunks_batch_blocking(
                &root,
                &index,
                &writer,
                &cfg,
                metrics.as_deref(),
                &chunks,
                file_hash,
                chunk_index_offset,
                position_collision_check,
            )
        })
        .await
        .map_err(|e| StagingError::Internal(format!("staging writer join: {e}")))?
    }

    /// fsync the current segment and record its durable byte boundary.
    pub async fn flush_pending(&self) -> Result<()> {
        let (segment_id, write_offset) = {
            let mut writer = self.writer.lock().await;
            if writer.pending_bytes() == 0 {
                return Ok(());
            }
            let id = writer.segment_id();
            let offset = writer.write_offset();
            let file = writer.file.try_clone()?;
            tokio::task::spawn_blocking(move || file.sync_data())
                .await
                .map_err(|e| StagingError::Internal(format!("fsync join: {e}")))??;
            writer.reset_pending();
            (id, offset)
        };

        if let Some(ref m) = self.metrics {
            m.inc_staging_fsyncs();
        }

        lock_index(&self.index)?.flush_pending(segment_id, write_offset)?;
        Ok(())
    }

    /// Read a staged chunk by hash, verifying CRC and Blake3.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::CrcMismatch`] on integrity failure,
    /// [`StagingError::HashMismatch`] if the data doesn't match the
    /// requested hash, or [`StagingError::Io`] on read failure.
    pub async fn get_chunk(&self, hash: &MerkleHash) -> Result<Option<Bytes>> {
        let hash_bytes: [u8; 32] = (*hash).into();

        let (locator, prepared_exists) = {
            let index = lock_index(&self.index)?;
            let locator = index.locate(&hash_bytes)?;
            let prepared_exists = locator.is_none()
                && index
                    .locate_prepared_batch(&[hash_bytes])?
                    .first()
                    .is_some_and(Option::is_some);
            let located = locator
                .map(|locator| {
                    self.readers
                        .get(locator.segment_id)
                        .map(|reader| (locator, reader))
                })
                .transpose()?;
            (located, prepared_exists)
        };
        let Some((locator, reader)) = locator else {
            if !prepared_exists {
                return Ok(None);
            }
            return self
                .get_chunks_batch(&[*hash])
                .await
                .map(|mut chunks| chunks.pop().map(|(_, data)| data));
        };

        // pread + CRC verification in spawn_blocking.
        let offset = locator.offset;
        let length = locator.length;
        let data = tokio::task::spawn_blocking(move || reader.read(offset, length))
            .await
            .map_err(|e| StagingError::Internal(format!("pread join: {e}")))??;

        if let Some(ref m) = self.metrics {
            m.add_staging_bytes_read(u64::from(length));
        }

        // Blake3 hash verification.
        let actual_hash = compute_data_hash(&data);
        if actual_hash != *hash {
            return Err(StagingError::HashMismatch {
                requested: hash.hex(),
                actual: actual_hash.hex(),
            });
        }

        Ok(Some(data))
    }

    /// Read multiple staged chunks in a batch.
    pub async fn get_chunks_batch(
        &self,
        hashes: &[MerkleHash],
    ) -> Result<Vec<(MerkleHash, Bytes)>> {
        read_staged_chunks_batch(
            &self.root,
            &self.index,
            &self.readers,
            self.metrics.as_deref(),
            hashes,
        )
        .await
    }

    /// Check if a chunk exists in staging (pure `SQLite` lookup, no FS stat).
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Internal`] on `SQLite` failure.
    #[expect(
        clippy::unused_async,
        reason = "async signature matches v1 API contract"
    )]
    pub async fn has_chunk(&self, hash: &MerkleHash) -> Result<bool> {
        let hash_bytes: [u8; 32] = (*hash).into();
        let index = lock_index(&self.index)?;
        Ok(index.chunk_exists_anywhere(&hash_bytes)?
            || index
                .locate_prepared_batch(&[hash_bytes])?
                .first()
                .is_some_and(Option::is_some))
    }

    /// Pre-insert a file row so pending rows can reference the final
    /// file hash while chunking is still in progress.
    ///
    /// Updates file metadata in place so calling `register_file`
    /// afterwards is safe and idempotent without detaching chunk rows.
    pub fn pre_register_file(&self, file_hash: &MerkleHash, total_bytes: u64) -> Result<()> {
        let fh: [u8; 32] = (*file_hash).into();
        lock_index(&self.index)?.insert_file(&fh, total_bytes)?;
        Ok(())
    }

    /// Pre-register a file with its original path for UX display.
    ///
    /// Same as [`Self::pre_register_file`] but also records the file path in
    /// the `file_paths` side table so the desktop UI can show filenames
    /// instead of raw hashes.
    pub fn pre_register_file_with_path(
        &self,
        file_hash: &MerkleHash,
        total_bytes: u64,
        file_path: &str,
    ) -> Result<()> {
        let fh: [u8; 32] = (*file_hash).into();
        let idx = lock_index(&self.index)?;
        idx.insert_file(&fh, total_bytes)?;
        idx.insert_file_path(&fh, file_path)?;
        Ok(())
    }

    /// Record the original file path for a staged file hash.
    ///
    /// Advisory — used by the clean filter to persist the path mapping
    /// after staging completes. Non-fatal if the file_paths table
    /// doesn't exist yet (old staging areas).
    pub fn record_file_path(&self, file_hash: &MerkleHash, file_path: &str) -> Result<()> {
        let fh: [u8; 32] = (*file_hash).into();
        lock_index(&self.index)?.insert_file_path(&fh, file_path)?;
        Ok(())
    }

    /// Create an attempt-unique staging batch before recording path leases.
    pub fn create_batch(&self) -> Result<StagingBatchId> {
        let batch_id = new_staging_batch_id();
        lock_index(&self.index)?.insert_batch(batch_id.as_str())?;
        Ok(batch_id)
    }

    /// Create one durable owner spanning every direct-stream file in an add.
    pub fn create_add_preparation(&self) -> Result<AddPreparationId> {
        let preparation_id = new_add_preparation_id();
        lock_index(&self.index)?.insert_add_preparation(preparation_id.as_str())?;
        Ok(preparation_id)
    }

    pub fn attach_add_preparation_batch(
        &self,
        preparation_id: &AddPreparationId,
        batch_id: &StagingBatchId,
    ) -> Result<()> {
        lock_index(&self.index)?
            .attach_add_preparation_batch(preparation_id.as_str(), batch_id.as_str())
    }

    pub(crate) fn claim_prepared_chunks(
        &self,
        preparation_id: &AddPreparationId,
        batch_id: &StagingBatchId,
        chunks: &[(MerkleHash, u64)],
    ) -> Result<Vec<index::PreparedChunkClaim>> {
        let chunks = chunks
            .iter()
            .map(|(hash, size)| (<[u8; 32]>::from(*hash), *size))
            .collect::<Vec<_>>();
        lock_index(&self.index)?.claim_prepared_chunks(
            preparation_id.as_str(),
            batch_id.as_str(),
            &chunks,
        )
    }

    pub(crate) fn register_preparation_payloads(
        &self,
        preparation_id: &AddPreparationId,
        owner_batch_id: &StagingBatchId,
        payloads: &[stream::StreamStagePreparedXorb],
    ) -> Result<()> {
        let payloads = payloads
            .iter()
            .map(|payload| {
                Ok(index::PreparedXorbWrite {
                    xorb_hash: payload.hash.into(),
                    payload_hash: blake3::Hash::from_hex(&payload.payload_hash)
                        .map(|hash| *hash.as_bytes())
                        .map_err(|error| {
                            StagingError::StagingCorrupt(format!(
                                "invalid prepared payload hash for {}: {error}",
                                payload.hash.hex()
                            ))
                        })?,
                    bytes: payload.bytes,
                    placements: payload
                        .placements
                        .iter()
                        .map(|placement| index::PreparedXorbPlacementWrite {
                            chunk_hash: placement.chunk_hash.into(),
                            chunk_index: placement.chunk_index,
                            uncompressed_size: placement.uncompressed_size,
                        })
                        .collect(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        lock_index(&self.index)?.register_preparation_payloads(
            preparation_id.as_str(),
            owner_batch_id.as_str(),
            &payloads,
        )
    }

    pub(crate) fn recording_authority_state(
        &self,
        batch_id: &StagingBatchId,
    ) -> Result<index::RecordingAuthorityState> {
        lock_index(&self.index)?.recording_authority_state(batch_id.as_str())
    }

    pub fn finalize_add_preparation(&self, preparation_id: &AddPreparationId) -> Result<()> {
        lock_index(&self.index)?.finalize_add_preparation(preparation_id.as_str())
    }

    pub fn abort_add_preparation(&self, preparation_id: &AddPreparationId) -> Result<()> {
        let removed = lock_index(&self.index)?.abort_add_preparation(preparation_id.as_str())?;
        remove_prepared_payload_files(&self.root, &removed)
    }

    /// Durably append one bounded ordered term batch to an open recipe recording.
    pub fn append_recipe_recording_terms(
        &self,
        batch_id: &StagingBatchId,
        start_occurrence: u64,
        start_offset: u64,
        chunks: &[(MerkleHash, u64)],
    ) -> Result<()> {
        lock_index(&self.index)?.append_recipe_recording_terms(
            batch_id.as_str(),
            start_occurrence,
            start_offset,
            chunks,
        )
    }

    pub(crate) fn append_recording_batch(
        &self,
        batch_id: &StagingBatchId,
        start_occurrence: u64,
        start_offset: u64,
        recipe_chunks: &[(MerkleHash, u64)],
        remote_chunks: &[ExistingChunkWrite],
    ) -> Result<()> {
        lock_index(&self.index)?.append_recording_batch(
            batch_id.as_str(),
            start_occurrence,
            start_offset,
            recipe_chunks,
            remote_chunks,
        )
    }

    /// Persist an unverified immutable recipe and lease it to one native-byte path.
    ///
    /// The recipe remains invisible to push until the next staging open
    /// physically verifies its chunk payloads and whole-file hash.
    pub fn record_recipe_lease(
        &self,
        batch_id: &StagingBatchId,
        path: &Path,
        recipe: &crate::recipe::FileRecipe,
    ) -> Result<()> {
        let path_bytes = staging_path_bytes(path);
        let index = lock_index(&self.index)?;
        index.insert_recipe_lease(
            batch_id.as_str(),
            &path_bytes,
            recipe,
            RecipeVerification::Pending,
        )?;
        Ok(())
    }

    /// Persist a recipe already proven by the caller's single source-byte read.
    ///
    /// The caller must have computed the file hash, ordered chunk hashes, and
    /// sizes from the same stable byte stream and staged those exact chunks.
    /// This attestation lets push consume the recipe without reconstructing the
    /// whole file a second time; missing chunks are still hash-checked on read.
    pub fn record_verified_recipe_lease(
        &self,
        batch_id: &StagingBatchId,
        path: &Path,
        recipe: &crate::recipe::FileRecipe,
    ) -> Result<()> {
        let path_bytes = staging_path_bytes(path);
        let index = lock_index(&self.index)?;
        index.insert_recipe_lease(
            batch_id.as_str(),
            &path_bytes,
            recipe,
            RecipeVerification::CallerVerified,
        )?;
        Ok(())
    }

    /// Persist a completed lease handoff without claiming that Git accepted it.
    ///
    /// Payloads must already be flushed, and every path in a batch must be handed off.
    /// Delegation freezes batch membership and excludes subsequent native
    /// index intents; an observed Git pointer permits push snapshot capture.
    pub fn delegate_publication(&self, entries: &[(&StagingBatchId, &Path)]) -> Result<()> {
        let entries = entries
            .iter()
            .map(|(batch, path)| (batch.as_str().to_owned(), staging_path_bytes(path)))
            .collect::<Vec<_>>();
        lock_index(&self.index)?.delegate_publication(&entries)
    }

    /// List immutable delegated leases for explicit maintenance reconciliation.
    pub fn delegated_publications(&self) -> Result<Vec<DelegatedPublication>> {
        lock_index(&self.index)?.delegated_publications()
    }

    /// Mark a batch as published after its Git index replacement commits.
    pub fn mark_batch_published(&self, batch_id: &StagingBatchId) -> Result<()> {
        let unleased = lock_index(&self.index)?.mark_batch_published(batch_id.as_str())?;
        remove_indexed_files(&self.root, &self.index, &unleased)?;
        Ok(())
    }

    /// Release the current staged owner for one exact path and file identity.
    pub fn release_published_path(
        &self,
        path: &Path,
        expected_file_hash: &MerkleHash,
    ) -> Result<bool> {
        let expected_file_hash: [u8; 32] = (*expected_file_hash).into();
        let Some(unowned) = lock_index(&self.index)?
            .release_path_head(&staging_path_bytes(path), &expected_file_hash)?
        else {
            return Ok(false);
        };
        remove_indexed_files(&self.root, &self.index, &unowned)?;
        Ok(true)
    }

    /// Persist the complete add publication intent before mutating Git's index.
    pub fn create_publication_intent(
        &self,
        entries: &[PublicationIntentEntry],
    ) -> Result<PublicationIntentId> {
        let intent_id = new_publication_intent_id();
        let stored = entries
            .iter()
            .map(|entry| {
                (
                    entry.batch_id.as_str().to_owned(),
                    staging_path_bytes(&entry.path),
                    entry.expected_pointer_oid.clone(),
                    entry.previous_index_state.clone(),
                )
            })
            .collect::<Vec<_>>();
        lock_index(&self.index)?.create_publication_intent(intent_id.as_str(), &stored)?;
        Ok(intent_id)
    }

    /// Atomically publish every batch recorded by an add publication intent.
    pub fn publish_publication_intent(&self, intent_id: &PublicationIntentId) -> Result<()> {
        let unleased = lock_index(&self.index)?.publish_publication_intent(intent_id.as_str())?;
        remove_indexed_files(&self.root, &self.index, &unleased)?;
        Ok(())
    }

    /// Return every unresolved add publication intent for Git-aware recovery.
    pub fn unresolved_publication_intents(&self) -> Result<Vec<UnresolvedPublicationIntent>> {
        unresolved_publication_intents(&self.index)
    }

    /// Preserve caller-attested committed recipe roots before rolling back a native intent.
    pub fn preserve_publication_history(
        &self,
        intent_id: &PublicationIntentId,
        recipe_hashes: &[MerkleHash],
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<()> {
        preserve_publication_history(&self.root, &self.index, intent_id, recipe_hashes, cancel)
    }

    /// Atomically remove an unresolved intent and every open batch it owns.
    pub fn rollback_publication_intent(
        &self,
        intent_id: &PublicationIntentId,
    ) -> Result<Vec<RetireStats>> {
        let unleased = lock_index(&self.index)?.rollback_publication_intent(intent_id.as_str())?;
        remove_indexed_files(&self.root, &self.index, &unleased)
    }

    /// Publish one complete recipe outside the multi-path `crab add` index transaction.
    ///
    /// Import and migration writers have their own durable commit boundary, so
    /// each path can publish independently. A failed publication removes the
    /// attempt lease and reclaims bytes only when no other batch owns them.
    pub fn publish_verified_recipe_lease(
        &self,
        path: &Path,
        recipe: &crate::recipe::FileRecipe,
    ) -> Result<StagingBatchId> {
        publish_verified_recipe_owner(
            &self.root,
            &self.index,
            path,
            recipe,
            Some(&path.to_string_lossy()),
        )
    }

    /// Publish one immutable recipe needed by not-yet-pushed Git history.
    ///
    /// History builders can emit several versions of one worktree path before
    /// their first push. A content-addressed internal owner keeps every version
    /// push-visible without weakening one-head-per-worktree-path ownership.
    pub fn publish_verified_history_recipe(
        &self,
        recipe: &crate::recipe::FileRecipe,
    ) -> Result<StagingBatchId> {
        let owner = PathBuf::from(".crab/history").join(recipe.file_hash().hex());
        publish_verified_recipe_owner(&self.root, &self.index, &owner, recipe, None)
    }

    /// Preserve a locally published recipe referenced by not-yet-pushed Git history.
    pub fn preserve_published_history_recipe(
        &self,
        file_hash: &MerkleHash,
        file_size: u64,
    ) -> Result<bool> {
        let Some(recipe) = self.published_recipe_for_file(file_hash)? else {
            // Successful prior pushes retire local ownership, so absence is normal.
            return Ok(false);
        };
        if recipe.file_size() != file_size {
            return Err(StagingError::StagingCorrupt(format!(
                "Git history pointer for {} records {file_size} bytes but its staged recipe records {} bytes",
                file_hash.hex(),
                recipe.file_size()
            )));
        }
        self.publish_verified_history_recipe(&recipe)?;
        Ok(true)
    }

    /// Remove one batch's leases and reclaim only recipes with no other owner.
    pub fn rollback_batch(&self, batch_id: &StagingBatchId) -> Result<Vec<RetireStats>> {
        let unleased = lock_index(&self.index)?.rollback_batch(batch_id.as_str())?;
        remove_indexed_files(&self.root, &self.index, &unleased)
    }

    /// Reclaim a recipe only when no path head/lease or push snapshot owns it.
    pub fn retire_file_if_unleased(&self, file_hash: &MerkleHash) -> Result<Option<RetireStats>> {
        let file_hash_bytes: [u8; 32] = (*file_hash).into();
        if lock_index(&self.index)?.has_file_owner(&file_hash_bytes)? {
            return Ok(None);
        }
        let retired = self.retire_file(file_hash)?;
        self.unregister_file(file_hash)?;
        Ok(Some(retired))
    }

    /// Move staged rows from a provisional hash to the final file hash.
    ///
    /// Used by the clean filter's streaming path: chunk bytes are
    /// written before the final Blake3 hash is known, then adopted
    /// under the final hash before the pointer is emitted.
    pub fn adopt_staged_file(
        &self,
        source_file_hash: &MerkleHash,
        target_file_hash: &MerkleHash,
        total_bytes: u64,
    ) -> Result<u64> {
        let source: [u8; 32] = (*source_file_hash).into();
        let target: [u8; 32] = (*target_file_hash).into();
        let adopted = lock_index(&self.index)?.adopt_file_hash(&source, &target, total_bytes)?;
        Ok(adopted)
    }

    /// Delete every staged chunk for a file from both `chunks` and
    /// `pending_chunks` and decrement the corresponding segments'
    /// `live_chunk_count`.
    ///
    /// Intended for the re-add path in `crab add`: chunks from a
    /// prior add for this file must be retired before the new chunks
    /// are staged, otherwise the new pending rows collide with the old
    /// `(file_hash, chunk_index)` positions after segment bytes have
    /// already been appended.
    ///
    /// A `file_hash` with no staged chunks returns empty stats — the
    /// method is a no-op in that case.
    pub fn retire_file(&self, file_hash: &MerkleHash) -> Result<RetireStats> {
        let fh: [u8; 32] = (*file_hash).into();
        let (rows_deleted, segments_touched) =
            lock_index(&self.index)?.delete_chunks_for_file(&fh)?;
        Ok(RetireStats {
            rows_deleted,
            segments_touched,
        })
    }

    /// Return the ordered list of chunk hashes staged for a given file.
    pub fn chunks_for_file(&self, file_hash: &MerkleHash) -> Result<Vec<MerkleHash>> {
        // Ordered occurrence visibility follows retained versions, including
        // native/delegated preparations. It does not attest Git publication.
        let recipe = lock_index(&self.index)?.retained_recipe_for_file(&(*file_hash).into())?;
        if let Some(recipe) = recipe {
            return collect_recipe_chunks(&self.index, &recipe)
                .map(|chunks| chunks.into_iter().map(|(hash, _)| hash).collect());
        }
        let fh: [u8; 32] = (*file_hash).into();
        let raw_hashes = lock_index(&self.index)?.chunks_for_file(&fh)?;
        Ok(raw_hashes.into_iter().map(MerkleHash::from).collect())
    }

    /// Return the ordered staged chunk hashes and sizes for a file.
    pub fn chunks_for_file_with_sizes(
        &self,
        file_hash: &MerkleHash,
    ) -> Result<Vec<(MerkleHash, u64)>> {
        // Ordered occurrence visibility follows retained versions, including
        // native/delegated preparations. It does not attest Git publication.
        let recipe = lock_index(&self.index)?.retained_recipe_for_file(&(*file_hash).into())?;
        if let Some(recipe) = recipe {
            return collect_recipe_chunks(&self.index, &recipe);
        }
        let fh: [u8; 32] = (*file_hash).into();
        let chunks = lock_index(&self.index)?.chunks_for_file_with_sizes(&fh)?;
        Ok(chunks
            .into_iter()
            .map(|(hash, size)| (MerkleHash::from(hash), size))
            .collect())
    }

    /// Whether every canonical recipe occurrence remains segment-backed.
    pub fn has_complete_segment_authority_for_recipe(
        &self,
        recipe: &crate::recipe::FileRecipe,
    ) -> Result<bool> {
        let index = lock_index(&self.index)?;
        let mut next = 0u64;
        while next < recipe.chunk_count() {
            if !index.recipe_page_has_segment_authority(recipe, next)? {
                return Ok(false);
            }
            next = next
                .checked_add(crate::recipe::RECIPE_PAGE_ENTRIES as u64)
                .ok_or_else(|| {
                    StagingError::StagingCorrupt(
                        "segment-authority recipe page overflow".to_owned(),
                    )
                })?;
        }
        Ok(true)
    }

    /// Return whether an exact raw segment payload remains locally readable.
    pub fn has_segment_payload(&self, chunk_hash: &MerkleHash, size: u64) -> Result<bool> {
        let chunk_hash: [u8; 32] = (*chunk_hash).into();
        lock_index(&self.index)?.chunk_payload_exists(&chunk_hash, size)
    }

    /// Return requested chunk hashes whose exact raw segment payload remains locally readable.
    pub fn segment_payloads_exist(
        &self,
        chunks: &[(MerkleHash, u64)],
    ) -> Result<HashSet<MerkleHash>> {
        let raw_chunks = chunks
            .iter()
            .map(|(hash, size)| ((*hash).into(), *size))
            .collect::<Vec<_>>();
        Ok(lock_index(&self.index)?
            .chunk_payloads_exist(&raw_chunks)?
            .into_iter()
            .map(MerkleHash::from)
            .collect())
    }

    /// Return the immutable recipe owned by a published staging batch.
    pub fn published_recipe_for_file(
        &self,
        file_hash: &MerkleHash,
    ) -> Result<Option<crate::recipe::FileRecipe>> {
        let file_hash: [u8; 32] = (*file_hash).into();
        lock_index(&self.index)?.published_recipe_for_file(&file_hash)
    }

    /// Return the newest verified but unpublished recipe for a path when all
    /// of its chunks remain reusable from local segment or prepared authority.
    pub fn unpublished_local_recipe_for_path(
        &self,
        path: &Path,
    ) -> Result<Option<crate::recipe::FileRecipe>> {
        lock_index(&self.index)?.unpublished_local_recipe_for_path(&staging_path_bytes(path))
    }

    /// Read one bounded page from an indexed immutable recipe.
    pub fn recipe_page(
        &self,
        recipe: &crate::recipe::FileRecipe,
        start_occurrence: u64,
    ) -> Result<crate::recipe::RecipePage> {
        lock_index(&self.index)?.recipe_page(recipe, start_occurrence)
    }

    /// Load proof-bearing remote authority for one bounded recipe page.
    pub fn recipe_remote_chunk_page(
        &self,
        recipe: &crate::recipe::FileRecipe,
        start_occurrence: u64,
    ) -> Result<Vec<(MerkleHash, push_plan::ExistingChunkCandidate)>> {
        indexed_recipe_remote_chunk_page(&self.index, recipe, start_occurrence)
    }

    /// Return whether the exact caller-verified recipe has local authority.
    pub fn has_verified_local_recipe(&self, recipe: &crate::recipe::FileRecipe) -> Result<bool> {
        Ok(lock_index(&self.index)?
            .verified_local_recipe(&recipe.hash())?
            .is_some_and(|stored| stored == *recipe))
    }

    /// Promote a verified add-time push plan into the staging index.
    pub async fn write_file_push_plan(&self, plan: &push_plan::FilePushPlan) -> Result<()> {
        let file_hash = plan.file_hash()?;
        let fh: [u8; 32] = file_hash.into();
        let recipe = lock_index(&self.index)?
            .published_recipe_for_file(&fh)?
            .ok_or_else(|| {
                StagingError::StagingCorrupt(format!(
                    "cannot publish add-time push plan before recipe {} is indexed",
                    file_hash.hex()
                ))
            })?;
        self.write_file_push_plan_for_recipe(plan, &recipe).await
    }

    /// Persist a push plan bound to the exact recipe sealed by the same stream.
    pub async fn write_file_push_plan_for_recipe(
        &self,
        plan: &push_plan::FilePushPlan,
        recipe: &crate::recipe::FileRecipe,
    ) -> Result<()> {
        let pair = (plan, recipe);
        self.write_file_push_plans_for_recipes(std::slice::from_ref(&pair))
            .await
    }

    /// Persist several verified push plans in one SQLite transaction.
    #[expect(
        clippy::unused_async,
        reason = "async signature matches the writable staging API"
    )]
    pub async fn write_file_push_plans_for_recipes(
        &self,
        plans: &[(&push_plan::FilePushPlan, &crate::recipe::FileRecipe)],
    ) -> Result<()> {
        if plans.is_empty() {
            return Ok(());
        }
        let mut file_hashes = Vec::with_capacity(plans.len());
        let mut recipe_hashes = Vec::with_capacity(plans.len());
        let mut existing_chunks = Vec::with_capacity(plans.len());
        let mut prepared_xorbs = Vec::with_capacity(plans.len());
        for (plan, recipe) in plans {
            let file_hash = validate_file_push_plan_matches_recipe(plan, recipe)?;
            file_hashes.push(<[u8; 32]>::from(file_hash));
            recipe_hashes.push(recipe.hash());
            existing_chunks.push(existing_chunk_index_records(plan)?);
            prepared_xorbs.push(prepared_xorb_index_records(plan)?);
        }
        let writes = (0..plans.len())
            .map(|index| index::FilePushPlanWrite {
                file_hash: &file_hashes[index],
                recipe_hash: &recipe_hashes[index],
                recording_batch_id: None,
                existing_chunks: &existing_chunks[index],
                prepared_xorbs: &prepared_xorbs[index],
            })
            .collect::<Vec<_>>();
        let removed = lock_index(&self.index)?.insert_file_push_plans(&writes)?;
        remove_prepared_payload_files(&self.root, &removed)?;
        Ok(())
    }

    /// Load the indexed add-time push plan for a file.
    #[expect(
        clippy::unused_async,
        reason = "async signature matches read-only staging API"
    )]
    pub async fn load_file_push_plan(
        &self,
        file_hash: &MerkleHash,
    ) -> Result<Option<push_plan::FilePushPlan>> {
        authoritative_file_push_plan(&self.root, &self.index, file_hash)
    }

    pub(crate) fn load_prepared_xorb_cache_for_chunks(
        &self,
        wanted_chunks: &[(MerkleHash, u64)],
    ) -> Result<push_plan::PreparedXorbCache> {
        indexed_prepared_xorb_cache_for_chunks(&self.root, &self.index, wanted_chunks)
    }

    pub(crate) fn prepared_payload_exclusive_to_recipe(
        &self,
        xorb_hash: &MerkleHash,
        recipe_hash: &[u8; 32],
    ) -> Result<bool> {
        lock_index(&self.index)?
            .prepared_payload_exclusive_to_recipe(&<[u8; 32]>::from(*xorb_hash), recipe_hash)
    }

    pub(crate) fn file_chunks_match(
        &self,
        file_hash: &MerkleHash,
        expected: &[(MerkleHash, u64)],
        expected_size: u64,
    ) -> Result<bool> {
        let fh: [u8; 32] = (*file_hash).into();
        lock_index(&self.index)?.file_chunks_match(&fh, expected, expected_size)
    }

    /// Register a file and its chunks in the index.
    ///
    /// For each chunk in the list, verifies canonical segment authority,
    /// then links the file to those locators in
    /// `chunks`. Segment `live_chunk_count` accounting is updated in
    /// the same transaction that replaces the chunk rows.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Internal`] if any chunk is not found in
    /// staging, or on `SQLite` failure.
    pub fn register_file(
        &self,
        file_hash: &MerkleHash,
        total_bytes: u64,
        chunks: &[(MerkleHash, u64)],
    ) -> Result<()> {
        let fh: [u8; 32] = (*file_hash).into();
        let idx = lock_index(&self.index)?;

        // Verify all chunks exist before inserting.
        for (ch, _size) in chunks {
            let ch_bytes: [u8; 32] = (*ch).into();
            if !idx.chunk_exists_anywhere(&ch_bytes)? {
                return Err(StagingError::Internal(format!(
                    "chunk {} not found in staging during register_file",
                    ch.hex()
                )));
            }
        }

        // Insert the file row.
        idx.insert_file(&fh, total_bytes)?;

        // Insert chunk rows with locator info from existing chunks/pending.
        let chunk_pairs: Vec<([u8; 32], u64)> = chunks
            .iter()
            .map(|(ch, size)| ((*ch).into(), *size))
            .collect();
        idx.insert_chunks_for_file(&fh, &chunk_pairs)?;

        debug!(
            file_hash = %file_hash.hex(),
            chunks = chunks.len(),
            "registered file"
        );

        Ok(())
    }

    /// Remove a file and its chunks from the staging index.
    ///
    /// Deletes the file row, all associated chunk and pending-chunk rows,
    /// and decrements `live_chunk_count` on affected segments. Segment
    /// files are not deleted here — the next `clean` or `compact` pass
    /// will reclaim dead space.
    ///
    /// Returns `true` if the file existed and was removed, `false` if it
    /// was not found in staging.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Internal`] on `SQLite` failure.
    pub fn unregister_file(&self, file_hash: &MerkleHash) -> Result<bool> {
        let fh: [u8; 32] = (*file_hash).into();
        let affected = {
            let idx = lock_index(&self.index)?;
            if !idx.file_exists(&fh)? {
                return Ok(false);
            }
            let (retired, payloads) = idx.remove_files(&[fh])?;
            drop(idx);
            remove_prepared_payload_files(&self.root, &payloads)?;
            retired
                .into_iter()
                .flat_map(|stats| stats.segments_touched)
                .collect::<Vec<_>>()
        };
        debug!(
            file_hash = %file_hash.hex(),
            segments_affected = affected.len(),
            "unregistered file from staging"
        );

        Ok(true)
    }

    /// Create a push-inflight marker file.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Io`] on filesystem failure.
    pub fn mark_push_inflight(&self, push_id: &str) -> Result<()> {
        let stale = mark_push_inflight_marker(&self.root, push_id)?;
        for stale_id in stale {
            self.discard_open_push_snapshot(&stale_id)?;
        }
        Ok(())
    }

    fn discard_open_push_snapshot(&self, push_id: &str) -> Result<()> {
        let unleased = lock_index(&self.index)?.discard_open_push_snapshot(push_id)?;
        remove_indexed_files(&self.root, &self.index, &unleased)?;
        Ok(())
    }

    /// Remove a push-inflight marker. Removing a non-existent marker is a no-op.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Io`] on filesystem failure.
    pub fn clear_push_inflight(&self, push_id: &str) -> Result<()> {
        clear_push_inflight_marker(&self.root, push_id)
    }

    /// List push-inflight marker IDs.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Io`] on filesystem failure.
    pub fn list_inflight(&self) -> Result<Vec<String>> {
        list_inflight_ids(&self.root)
    }

    /// Remove orphan segments with zero live chunks.
    ///
    /// Completes in O(segments), never walks individual chunks on disk.
    /// Returns the number of segments removed and accumulated stats for
    /// `bytes_reclaimed` and `chunks_reclaimed`.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Internal`] on `SQLite` failure or
    /// [`StagingError::Io`] on filesystem failure.
    pub fn sweep_orphans(&self) -> Result<(u64, u64, u64)> {
        let segments_dir = self.root.join("segments");
        let idx = lock_index(&self.index)?;

        let candidates = idx.sweep_candidates()?;
        let mut segments_removed: u64 = 0;
        let mut bytes_reclaimed: u64 = 0;
        let mut chunks_reclaimed: u64 = 0;

        for seg_id in &candidates {
            let (size_bytes, chunk_count) = idx.segment_info(*seg_id)?;

            let seg_path = segments_dir.join(format!("{seg_id:016x}.seg"));
            match std::fs::remove_file(&seg_path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // Already gone — still drop the index rows.
                }
                Err(e) => return Err(e.into()),
            }

            idx.drop_segment(*seg_id)?;

            segments_removed += 1;
            bytes_reclaimed += size_bytes;
            chunks_reclaimed += chunk_count;
        }

        drop(idx);

        // fsync the segments directory after the batch unlink.
        if segments_removed > 0 {
            let dir_fd = File::open(&segments_dir)?;
            dir_fd.sync_all()?;
        }

        debug!(
            segments_removed,
            bytes_reclaimed, chunks_reclaimed, "sweep_orphans complete"
        );

        Ok((segments_removed, bytes_reclaimed, chunks_reclaimed))
    }

    /// Clean staging: remove stale markers, sweep orphans, optionally compact.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Internal`] on `SQLite` failure or
    /// [`StagingError::Io`] on filesystem failure.
    pub fn clean(&self) -> Result<StagingCleanStats> {
        // Exclusive byte admission excludes push readers, while ready recipe
        // pins retain metadata without that global lock. Preserve live pins;
        // compaction and recovery keep their canonical payload inventory.
        let mut active_pins = HashSet::new();
        let mut stale_markers_removed: u64 = 0;
        for marker in list_inflight_markers(&self.root)? {
            if marker.read_pin && marker_is_active(&marker)? {
                active_pins.insert(marker.id);
                continue;
            }
            match std::fs::remove_file(marker.path) {
                Ok(()) => stale_markers_removed += 1,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let snapshots = lock_index(&self.index)?.push_snapshot_states()?;
        for (snapshot_id, state) in snapshots {
            if active_pins.contains(&snapshot_id) {
                continue;
            }
            if state == "open" {
                self.discard_open_push_snapshot(&snapshot_id)?;
                continue;
            }
            let unleased = lock_index(&self.index)?.retire_push_snapshot(&snapshot_id)?;
            remove_indexed_files(&self.root, &self.index, &unleased)?;
            lock_index(&self.index)?.remove_push_snapshot(&snapshot_id)?;
        }
        let unowned = lock_index(&self.index)?.reclaim_superseded_ownership()?;
        remove_indexed_files(&self.root, &self.index, &unowned)?;

        // 2. Sweep orphan segments.
        let (segments_removed, bytes_reclaimed, chunks_reclaimed) = self.sweep_orphans()?;

        // 3. Compact if auto_compact is enabled.
        let mut segments_compacted: u64 = 0;
        if self.cfg.auto_compact {
            let compaction_stats = self.compact_sync(true).unwrap_or_default();
            segments_compacted = compaction_stats.segments_compacted;
        }

        debug!(
            segments_removed,
            segments_compacted,
            bytes_reclaimed,
            chunks_reclaimed,
            stale_markers_removed,
            "clean complete"
        );

        Ok(StagingCleanStats {
            segments_removed,
            segments_compacted,
            bytes_reclaimed,
            chunks_reclaimed,
            stale_markers_removed,
        })
    }

    /// Reclaim segments that were rolled over but never sealed (pre-fix
    /// orphans) or otherwise abandoned with no chunk locator rows.
    ///
    /// Skips the writer's live current segment unless it has no chunk
    /// locator rows and still has non-zero bytes on disk.
    ///
    /// Refuses to run when push-inflight markers exist unless `force`
    /// is true.
    ///
    /// A segment is "abandoned" when it has zero rows in both `chunks`
    /// and `pending_chunks`. Pending rows can be valid staged content
    /// waiting for push, so cleanup must not treat them as disposable.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Internal`] on `SQLite` failure or
    /// [`StagingError::Io`] on filesystem failure.
    pub async fn clean_abandoned(&self, force: bool) -> Result<(u64, u64, u64)> {
        if !force {
            let inflight = blocking_inflight_ids(&self.root)?;
            if !inflight.is_empty() {
                return Err(StagingError::StagingCorrupt(format!(
                    "clean_abandoned refused: {} push(es) inflight. \
                     Wait for them to finish, or pass force=true.",
                    inflight.len()
                )));
            }
        }

        let mut writer = self.writer.lock().await;
        let current_id = writer.segment_id();
        let current_write_offset = writer.write_offset();
        let segments_dir = self.root.join("segments");
        // Preserve writer -> index lock ordering. Capture and deletion stay in
        // one synchronous section so a new claim cannot race reclamation.
        let idx = lock_index(&self.index)?;
        let candidates = idx.abandoned_segments(current_id)?;
        let committed = idx.segment_committed_chunk_count(current_id)?;
        let pending = idx.segment_pending_chunk_count(current_id)?;
        let current_size = idx.segment_info(current_id)?.0.max(current_write_offset);
        let current_is_abandoned = committed == 0
            && pending == 0
            && !idx.segment_has_payloads(current_id)?
            && current_size > 0;

        let mut segments_removed: u64 = 0;
        let mut bytes_reclaimed: u64 = 0;
        let mut pending_removed: u64 = 0;

        for (seg_id, size_bytes) in &candidates {
            let n = idx.delete_pending_for_segment(*seg_id)?;
            pending_removed += n;

            let seg_path = segments_dir.join(format!("{seg_id:016x}.seg"));
            match std::fs::remove_file(&seg_path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }

            idx.drop_segment(*seg_id)?;

            segments_removed += 1;
            bytes_reclaimed += size_bytes;
        }

        // Reset the current segment when it has bytes on disk but no
        // locator rows. Keep the writer running by rolling it onto a
        // fresh segment id with an empty `current.seg`.
        if current_is_abandoned {
            let old_size = current_size;
            let n_pending = idx.delete_pending_for_segment(current_id)?;
            idx.drop_segment(current_id)?;

            // Drop the existing current.seg, reallocate a fresh id
            // under the writer lock, and rotate the writer onto it.
            let tmp_path = segments_dir.join("current.seg");
            match std::fs::remove_file(&tmp_path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }

            let new_id = idx.allocate_segment_id()?;
            idx.register_current_segment(new_id)?;
            *writer = SegmentWriter::new(
                &segments_dir,
                new_id,
                self.cfg.segment_target_bytes,
                self.cfg.segment_hard_cap_bytes,
            )?;

            segments_removed += 1;
            bytes_reclaimed += old_size;
            pending_removed += n_pending;

            debug!(
                old_segment_id = current_id,
                new_segment_id = new_id,
                reclaimed = old_size,
                pending_removed = n_pending,
                "reset orphan current segment"
            );
        }

        if segments_removed > 0 {
            let dir_fd = File::open(&segments_dir)?;
            dir_fd.sync_all()?;
        }

        // Sweep any pending_chunks rows whose segment was dropped by
        // a previous run that missed the pending cleanup. Safe because
        // no segment row → no .seg file → no way to ever read those
        // chunks back.
        let orphan_pending = idx.delete_orphan_pending_rows()?;
        pending_removed += orphan_pending;

        debug!(
            segments_removed,
            bytes_reclaimed, pending_removed, orphan_pending, "clean_abandoned complete"
        );

        Ok((segments_removed, bytes_reclaimed, pending_removed))
    }

    /// Return a point-in-time snapshot of staging statistics.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Internal`] on `SQLite` failure.
    pub fn stats(&self) -> Result<stats::StagingStats> {
        let current_segment_bytes = self.writer.blocking_lock().write_offset();
        let idx = lock_index(&self.index)?;
        idx.staging_stats(current_segment_bytes)
    }

    pub fn lifecycle_health(&self) -> Result<stats::StagingLifecycleHealth> {
        lock_index(&self.index)?.lifecycle_health()
    }

    /// List registered files while holding the exclusive staging handle.
    pub fn list_files(&self) -> Result<Vec<index::StagedFileInfo>> {
        lock_index(&self.index)?.list_files_with_chunks()
    }

    /// Compact segments whose dead-byte ratio exceeds the threshold.
    ///
    /// Refuses to run when push-inflight markers exist. Use
    /// [`compact_force`](Self::compact_force) to bypass this check.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Internal`] on `SQLite` failure or
    /// [`StagingError::Io`] on filesystem failure.
    #[expect(
        clippy::unused_async,
        reason = "async signature for API consistency with other staging methods"
    )]
    pub async fn compact(&self) -> Result<CompactionStats> {
        self.compact_sync(false)
    }

    /// Force compaction even when push-inflight markers exist.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Internal`] on `SQLite` failure or
    /// [`StagingError::Io`] on filesystem failure.
    #[expect(
        clippy::unused_async,
        reason = "async signature for API consistency with other staging methods"
    )]
    pub async fn compact_force(&self) -> Result<CompactionStats> {
        self.compact_sync(true)
    }

    /// Synchronous compaction implementation.
    ///
    /// When `force` is false, refuses to run if push-inflight markers exist.
    fn compact_sync(&self, force: bool) -> Result<CompactionStats> {
        if !force {
            let inflight = blocking_inflight_ids(&self.root)?;
            if !inflight.is_empty() {
                debug!(
                    inflight_count = inflight.len(),
                    "compaction skipped: push-inflight markers present"
                );
                if let Some(ref m) = self.metrics {
                    m.inc_staging_compactions_skipped_inflight();
                }
                return Ok(CompactionStats::default());
            }
        }

        let segments_dir = self.root.join("segments");
        let dead_ratio = self.cfg.compact_dead_ratio;

        let candidates = lock_index(&self.index)?.compaction_candidates(dead_ratio)?;

        if candidates.is_empty() {
            return Ok(CompactionStats::default());
        }

        let mut total_stats = CompactionStats::default();

        for old_segment_id in &candidates {
            let stats = self.compact_one_segment(*old_segment_id, &segments_dir)?;
            total_stats.segments_compacted += stats.segments_compacted;
            total_stats.bytes_reclaimed += stats.bytes_reclaimed;
            total_stats.chunks_moved += stats.chunks_moved;
        }

        tracing::info!(
            segments_compacted = total_stats.segments_compacted,
            bytes_reclaimed = total_stats.bytes_reclaimed,
            chunks_moved = total_stats.chunks_moved,
            "compacted"
        );

        if let Some(ref m) = self.metrics {
            for _ in 0..total_stats.segments_compacted {
                m.inc_staging_segments_compacted();
            }
        }

        Ok(total_stats)
    }

    /// Compact a single segment: read live chunks from old, write to new,
    /// swap locators atomically, delete old file.
    fn compact_one_segment(
        &self,
        old_segment_id: u64,
        segments_dir: &Path,
    ) -> Result<CompactionStats> {
        // Keep capture, locator transfer and unlink under one owner lock.
        // Writers/retirement cannot invalidate the captured payload set while
        // the physical records are copied; no await occurs in this section.
        let index = lock_index(&self.index)?;
        let live_chunks = index.live_chunks_for_segment(old_segment_id)?;

        if live_chunks.is_empty() {
            return Ok(CompactionStats::default());
        }

        // Allocate a new segment id for the compacted output.
        // Allocation is provisional until durable bytes and every locator move
        // commit together. A copy/SQL failure cannot publish a second current.
        let (transaction, new_segment_id) = index.begin_compaction()?;

        // Open the old segment for reading.
        let old_reader = self.readers.get(old_segment_id)?;

        // Write to a temp file first — if we crash before the SQLite tx
        // commits, recovery discards the orphan temp (Req S3.4 / S5.4).
        let tmp_path = segments_dir.join("current.seg.tmp");
        let new_seg_path = segments_dir.join(format!("{new_segment_id:016x}.seg"));

        let mut new_file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&tmp_path)?;

        let mut new_offset: u64 = 0;
        let mut updates = Vec::with_capacity(live_chunks.len());

        for (chunk_hash, locator) in &live_chunks {
            let data = old_reader.read(locator.offset, locator.length)?;

            // Re-encode and write to the new segment.
            let record = segment::encode_record(&data);
            std::io::Write::write_all(&mut new_file, &record)?;

            updates.push((*chunk_hash, new_offset));

            new_offset += record.len() as u64;
        }

        // fsync the new segment before making it visible.
        new_file.sync_data()?;
        drop(new_file);

        // Rename temp → final name (atomic on POSIX).
        std::fs::rename(&tmp_path, &new_seg_path)?;

        // fsync the directory to make the rename durable.
        let dir_fd = File::open(segments_dir)?;
        dir_fd.sync_all()?;

        // Atomic locator swap in SQLite.
        Index::swap_locators(
            transaction,
            old_segment_id,
            new_segment_id,
            new_offset,
            &updates,
        )?;

        // Now safe to delete the old segment file.
        let old_seg_path = segments_dir.join(format!("{old_segment_id:016x}.seg"));
        let old_size = std::fs::metadata(&old_seg_path).map_or(0, |m| m.len());

        match std::fs::remove_file(&old_seg_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }

        // fsync directory after unlink.
        let dir_fd = File::open(segments_dir)?;
        dir_fd.sync_all()?;

        let bytes_reclaimed = old_size.saturating_sub(new_offset);

        debug!(
            old_segment_id,
            new_segment_id,
            chunks_moved = updates.len(),
            bytes_reclaimed,
            "compacted segment"
        );

        Ok(CompactionStats {
            segments_compacted: 1,
            bytes_reclaimed,
            chunks_moved: updates.len() as u64,
        })
    }

    /// Explicitly close the staging area, flushing and releasing resources.
    ///
    /// Flushes any pending chunks, fsyncs the current segment, and drops
    /// all resources. The advisory flock is released when the lock file
    /// handle is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Io`] on fsync failure or
    /// [`StagingError::Internal`] on `SQLite` failure.
    pub async fn close(self) -> Result<()> {
        // Flush any remaining pending chunks.
        self.flush_pending().await?;
        // Dropping self releases the writer, readers, index, and lock file.
        Ok(())
    }

    /// Path to the staging root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Attach shared metrics counters for staging operations.
    ///
    /// Call after construction to wire staging events into the
    /// application-wide [`StagingMetrics`] instance.
    pub fn set_metrics<M>(&mut self, metrics: Arc<M>)
    where
        M: StagingMetrics + 'static,
    {
        self.metrics = Some(metrics);
    }
}

impl Drop for StagingArea {
    fn drop(&mut self) {
        // All resources are RAII-managed and close deterministically:
        // - SQLite Connection closes when the Index is dropped
        //   (Mutex<Index> → Index → Connection::drop)
        // - Segment writer fd closes when SegmentWriter is dropped
        //   (tokio::sync::Mutex<SegmentWriter> → SegmentWriter → File::drop)
        // - Reader pool fds close when ReaderPool is dropped
        //   (Arc<File> refcounts reach zero → File::drop)
        // - Advisory flock releases when _lock_file is dropped
        //   (File::drop closes the fd, kernel releases the flock)
    }
}

// --- StagingAreaReadOnly implementation ---

impl StagingAreaReadOnly {
    /// Open a shared push handle to the staging area.
    ///
    /// Acquires a shared (`LOCK_SH`) advisory flock so multiple readers
    /// can coexist with each other (but not with an exclusive writer
    /// that hasn't released yet). No segment writer is opened; lifecycle-only
    /// index writes remain serialized by SQLite WAL transactions.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::StagingLocked`] if an exclusive lock
    /// cannot be shared (should not happen in normal operation),
    /// [`StagingError::StagingCorrupt`] if the layout is invalid, or
    /// [`StagingError::Io`] on filesystem failure.
    pub async fn open(root: PathBuf) -> Result<Self> {
        let staging = Self::open_with_lock(root, LockAcquisition::NonBlocking)?;
        complete_recipe_payload_validation(&staging.root, &staging.index, &staging.readers).await?;
        Ok(staging)
    }

    /// Read-only open, blocking up to `budget` for a writer to release.
    ///
    /// Used by the push pipeline so a concurrent clean filter session
    /// that holds the exclusive write lock queues the push instead of
    /// failing it — which matters because the clean filter is often
    /// invoked by `git status` / IDE integrations while the user is
    /// pushing.
    pub async fn open_blocking(root: PathBuf, budget: std::time::Duration) -> Result<Self> {
        let staging = Self::open_with_lock(root, LockAcquisition::Blocking(budget))?;
        complete_recipe_payload_validation(&staging.root, &staging.index, &staging.readers).await?;
        Ok(staging)
    }

    /// Read-only open with the default blocking budget
    /// (currently 120 seconds).
    pub async fn open_blocking_default(root: PathBuf) -> Result<Self> {
        let staging = Self::open_with_lock(
            root,
            LockAcquisition::Blocking(FLOCK_BLOCKING_DEFAULT_BUDGET),
        )?;
        complete_recipe_payload_validation(&staging.root, &staging.index, &staging.readers).await?;
        Ok(staging)
    }

    /// Shared implementation for read-only open variants.
    fn open_with_lock(root: PathBuf, acq: LockAcquisition) -> Result<Self> {
        if !root.exists() {
            return Err(StagingError::NotFound {
                path: root.display().to_string(),
            });
        }

        let lock_file = match acq {
            LockAcquisition::NonBlocking => acquire_flock_shared(&root)?,
            LockAcquisition::Blocking(budget) => acquire_flock_shared_blocking(&root, budget)?,
        };

        Self::open_with_acquired_lock(root, lock_file)
    }

    async fn open_for_file(
        root: PathBuf,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Self> {
        let lock = acquire_file_read_lock(&root, cancel).await?;
        let staging =
            tokio::task::spawn_blocking(move || Self::open_with_acquired_lock(root, lock))
                .await
                .map_err(|error| StagingError::Io(std::io::Error::other(error)))??;
        complete_recipe_payload_validation(&staging.root, &staging.index, &staging.readers).await?;
        if cancel.is_cancelled() {
            return Err(StagingError::Cancelled);
        }
        Ok(staging)
    }

    fn open_with_acquired_lock(root: PathBuf, lock_file: File) -> Result<Self> {
        let db_path = root.join("index.db");
        if !db_path.exists() {
            return Err(StagingError::NotFound {
                path: db_path.display().to_string(),
            });
        }
        let index = Index::open_readonly(&db_path)?;

        let segments_dir = root.join("segments");
        let cfg = StagingConfig::default();
        let readers = ReaderPool::new(segments_dir, cfg.fd_pool_size);

        debug!(root = %root.display(), "staging area opened (read-only)");

        Ok(Self {
            root,
            index: Arc::new(Mutex::new(index)),
            readers: Arc::new(readers),
            metrics: None,
            _lock_file: lock_file,
        })
    }

    /// Read a staged chunk by hash, verifying CRC and Blake3.
    pub async fn get_chunk(&self, hash: &MerkleHash) -> Result<Option<Bytes>> {
        let hash_bytes: [u8; 32] = (*hash).into();

        let (locator, prepared_exists) = {
            let index = lock_index(&self.index)?;
            let locator = index.locate(&hash_bytes)?;
            let prepared_exists = locator.is_none()
                && index
                    .locate_prepared_batch(&[hash_bytes])?
                    .first()
                    .is_some_and(Option::is_some);
            let located = locator
                .map(|locator| {
                    self.readers
                        .get(locator.segment_id)
                        .map(|reader| (locator, reader))
                })
                .transpose()?;
            (located, prepared_exists)
        };
        let Some((locator, reader)) = locator else {
            if !prepared_exists {
                return Ok(None);
            }
            return self
                .get_chunks_batch(&[*hash])
                .await
                .map(|mut chunks| chunks.pop().map(|(_, data)| data));
        };

        let offset = locator.offset;
        let length = locator.length;
        let data = tokio::task::spawn_blocking(move || reader.read(offset, length))
            .await
            .map_err(|e| StagingError::Internal(format!("pread join: {e}")))??;

        if let Some(ref m) = self.metrics {
            m.add_staging_bytes_read(u64::from(length));
        }

        let actual_hash = compute_data_hash(&data);
        if actual_hash != *hash {
            return Err(StagingError::HashMismatch {
                requested: hash.hex(),
                actual: actual_hash.hex(),
            });
        }

        Ok(Some(data))
    }

    /// Read multiple staged chunks in a batch.
    ///
    /// Resolves all locators in a single SQLite round-trip, groups reads
    /// by segment file (sorted by offset for sequential access), and
    /// verifies CRC32C + blake3 for each chunk. Returns chunks in the
    /// same order as `hashes`.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::ChunkNotFound`] if any requested hash is
    /// absent from staging. Same verification errors as [`Self::get_chunk`]
    /// on corruption: [`StagingError::CrcMismatch`],
    /// [`StagingError::HashMismatch`], or [`StagingError::Io`].
    pub async fn get_chunks_batch(
        &self,
        hashes: &[MerkleHash],
    ) -> Result<Vec<(MerkleHash, Bytes)>> {
        read_staged_chunks_batch(
            &self.root,
            &self.index,
            &self.readers,
            self.metrics.as_deref(),
            hashes,
        )
        .await
    }

    /// Begin one disk-backed residual plan for bounded recipe-page appends.
    pub fn begin_coalesced_chunk_read_plan(&self) -> Result<CoalescedChunkReadPlan<'_>> {
        CoalescedChunkReadPlan::new(self)
    }

    /// Check if a chunk exists in staging.
    #[expect(
        clippy::unused_async,
        reason = "async signature matches StagingArea API"
    )]
    pub async fn has_chunk(&self, hash: &MerkleHash) -> Result<bool> {
        let hash_bytes: [u8; 32] = (*hash).into();
        let index = lock_index(&self.index)?;
        Ok(index.chunk_exists_anywhere(&hash_bytes)?
            || index
                .locate_prepared_batch(&[hash_bytes])?
                .first()
                .is_some_and(Option::is_some))
    }

    /// Return the ordered list of chunk hashes staged for a given file.
    pub fn chunks_for_file(&self, file_hash: &MerkleHash) -> Result<Vec<MerkleHash>> {
        // Ordered occurrence visibility follows retained versions, including
        // native/delegated preparations. It does not attest Git publication.
        let recipe = lock_index(&self.index)?.retained_recipe_for_file(&(*file_hash).into())?;
        if let Some(recipe) = recipe {
            return collect_recipe_chunks(&self.index, &recipe)
                .map(|chunks| chunks.into_iter().map(|(hash, _)| hash).collect());
        }
        let fh: [u8; 32] = (*file_hash).into();
        let raw_hashes = lock_index(&self.index)?.chunks_for_file(&fh)?;
        Ok(raw_hashes.into_iter().map(MerkleHash::from).collect())
    }

    /// Return the ordered staged chunk hashes and sizes for a file.
    pub fn chunks_for_file_with_sizes(
        &self,
        file_hash: &MerkleHash,
    ) -> Result<Vec<(MerkleHash, u64)>> {
        // Ordered occurrence visibility follows retained versions, including
        // native/delegated preparations. It does not attest Git publication.
        let recipe = lock_index(&self.index)?.retained_recipe_for_file(&(*file_hash).into())?;
        if let Some(recipe) = recipe {
            return collect_recipe_chunks(&self.index, &recipe);
        }
        let fh: [u8; 32] = (*file_hash).into();
        let chunks = lock_index(&self.index)?.chunks_for_file_with_sizes(&fh)?;
        Ok(chunks
            .into_iter()
            .map(|(hash, size)| (MerkleHash::from(hash), size))
            .collect())
    }

    /// Whether every canonical recipe occurrence remains segment-backed.
    pub fn has_complete_segment_authority_for_recipe(
        &self,
        recipe: &crate::recipe::FileRecipe,
    ) -> Result<bool> {
        let index = lock_index(&self.index)?;
        let mut next = 0u64;
        while next < recipe.chunk_count() {
            if !index.recipe_page_has_segment_authority(recipe, next)? {
                return Ok(false);
            }
            next = next
                .checked_add(crate::recipe::RECIPE_PAGE_ENTRIES as u64)
                .ok_or_else(|| {
                    StagingError::StagingCorrupt(
                        "segment-authority recipe page overflow".to_owned(),
                    )
                })?;
        }
        Ok(true)
    }

    /// Return whether an exact raw segment payload remains locally readable.
    pub fn has_segment_payload(&self, chunk_hash: &MerkleHash, size: u64) -> Result<bool> {
        let chunk_hash: [u8; 32] = (*chunk_hash).into();
        lock_index(&self.index)?.chunk_payload_exists(&chunk_hash, size)
    }

    /// Return requested chunk hashes whose exact raw segment payload remains locally readable.
    pub fn segment_payloads_exist(
        &self,
        chunks: &[(MerkleHash, u64)],
    ) -> Result<HashSet<MerkleHash>> {
        let raw_chunks = chunks
            .iter()
            .map(|(hash, size)| ((*hash).into(), *size))
            .collect::<Vec<_>>();
        Ok(lock_index(&self.index)?
            .chunk_payloads_exist(&raw_chunks)?
            .into_iter()
            .map(MerkleHash::from)
            .collect())
    }

    /// Return the immutable recipe owned by a published staging batch.
    pub fn published_recipe_for_file(
        &self,
        file_hash: &MerkleHash,
    ) -> Result<Option<crate::recipe::FileRecipe>> {
        let file_hash: [u8; 32] = (*file_hash).into();
        lock_index(&self.index)?.published_recipe_for_file(&file_hash)
    }

    /// Return published immutable recipes for several file hashes in one index read.
    pub fn published_recipes_for_files(
        &self,
        file_hashes: &[MerkleHash],
    ) -> Result<HashMap<MerkleHash, Option<crate::recipe::FileRecipe>>> {
        let raw_hashes = file_hashes
            .iter()
            .map(|file_hash| (*file_hash).into())
            .collect::<Vec<[u8; 32]>>();
        Ok(lock_index(&self.index)?
            .published_recipes_for_files(&raw_hashes)?
            .into_iter()
            .map(|(file_hash, recipe)| (MerkleHash::from(file_hash), recipe))
            .collect())
    }

    /// Load delegated recipes only for the Git pointers selected by the caller.
    pub fn external_recipes_for_files(
        &self,
        file_hashes: &[MerkleHash],
    ) -> Result<HashMap<MerkleHash, Option<crate::recipe::FileRecipe>>> {
        let hashes = file_hashes
            .iter()
            .map(|hash| (*hash).into())
            .collect::<Vec<[u8; 32]>>();
        Ok(lock_index(&self.index)?
            .external_recipes_for_files(&hashes)?
            .into_iter()
            .map(|(hash, recipe)| (MerkleHash::from(hash), recipe))
            .collect())
    }

    /// Read one bounded page from an indexed immutable recipe.
    pub fn recipe_page(
        &self,
        recipe: &crate::recipe::FileRecipe,
        start_occurrence: u64,
    ) -> Result<crate::recipe::RecipePage> {
        lock_index(&self.index)?.recipe_page(recipe, start_occurrence)
    }

    /// Load proof-bearing remote authority for one bounded recipe page.
    pub fn recipe_remote_chunk_page(
        &self,
        recipe: &crate::recipe::FileRecipe,
        start_occurrence: u64,
    ) -> Result<Vec<(MerkleHash, push_plan::ExistingChunkCandidate)>> {
        indexed_recipe_remote_chunk_page(&self.index, recipe, start_occurrence)
    }

    /// Load a bounded range of proof-bearing remote authority for an immutable recipe.
    pub fn recipe_remote_chunk_range(
        &self,
        recipe: &crate::recipe::FileRecipe,
        start_occurrence: u64,
        end_occurrence: u64,
    ) -> Result<Vec<(MerkleHash, push_plan::ExistingChunkCandidate)>> {
        indexed_recipe_remote_chunk_range(&self.index, recipe, start_occurrence, end_occurrence)
    }

    /// Load the indexed add-time push plan for a file.
    #[expect(
        clippy::unused_async,
        reason = "async signature matches writable staging API"
    )]
    pub async fn load_file_push_plan(
        &self,
        file_hash: &MerkleHash,
    ) -> Result<Option<push_plan::FilePushPlan>> {
        authoritative_file_push_plan(&self.root, &self.index, file_hash)
    }

    /// Load prepared xorb authority for several published recipes in one index read.
    pub fn prepared_xorbs_for_recipes(
        &self,
        recipe_hashes: &[MerkleHash],
    ) -> Result<HashMap<MerkleHash, Vec<push_plan::PlannedXorb>>> {
        let raw_hashes = recipe_hashes
            .iter()
            .map(|recipe_hash| (*recipe_hash).into())
            .collect::<Vec<[u8; 32]>>();
        let stored = lock_index(&self.index)?.prepared_xorbs_for_recipes(&raw_hashes)?;
        stored
            .into_iter()
            .map(|(recipe_hash, xorbs)| {
                let xorbs = xorbs
                    .into_iter()
                    .map(|stored| push_plan::PlannedXorb {
                        hash: MerkleHash::from(stored.xorb_hash).hex(),
                        payload_hash: blake3::Hash::from(stored.payload_hash).to_hex().to_string(),
                        bytes: stored.bytes,
                        upload: true,
                        placements: stored
                            .placements
                            .into_iter()
                            .map(|placement| push_plan::PlannedPlacement {
                                chunk_hash: MerkleHash::from(placement.chunk_hash).hex(),
                                xorb_hash: MerkleHash::from(stored.xorb_hash).hex(),
                                chunk_index: placement.chunk_index,
                                uncompressed_size: placement.uncompressed_size,
                            })
                            .collect(),
                    })
                    .collect();
                Ok((MerkleHash::from(recipe_hash), xorbs))
            })
            .collect()
    }

    /// Retire the staged chunks for a successfully-pushed file.
    ///
    /// Removes every `chunks` row with this `file_hash` and decrements
    /// `live_chunk_count` on each touched segment. Segments that drop
    /// to zero live chunks and are sealed become eligible for reclaim
    /// on the next `sweep_orphans` call — this method does not touch
    /// segment files on disk.
    ///
    /// Only the index lock is acquired (not a segment writer lock), so
    /// concurrent clean-filter staging work is unaffected. Safe to
    /// call from the post-push cleanup path. A `file_hash` with no
    /// staged chunks (e.g. a fast-path pointer) returns an empty
    /// [`RetireStats`] — the method is a no-op in that case.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Internal`] on `SQLite` failure.
    #[expect(
        clippy::unused_async,
        reason = "async signature matches the rest of the staging API; callers already await"
    )]
    pub async fn retire_file(&self, file_hash: &MerkleHash) -> Result<RetireStats> {
        self.retire_file_now(file_hash)
    }

    fn retire_file_now(&self, file_hash: &MerkleHash) -> Result<RetireStats> {
        let fh: [u8; 32] = (*file_hash).into();
        let (rows_deleted, segments_touched) =
            lock_index(&self.index)?.delete_chunks_for_file(&fh)?;
        Ok(RetireStats {
            rows_deleted,
            segments_touched,
        })
    }

    /// Mark a staged batch published after the Git index commit.
    pub fn mark_batch_published(&self, batch_id: &StagingBatchId) -> Result<()> {
        let unleased = lock_index(&self.index)?.mark_batch_published(batch_id.as_str())?;
        remove_indexed_files(&self.root, &self.index, &unleased)?;
        Ok(())
    }

    /// Publish a single-file batch under a distinct unpushed-history owner.
    ///
    /// Later path publications cannot supersede this version. Published batches
    /// cannot be rolled back; push snapshots retire them after remote publication.
    /// Active native/delegated handoffs must finish through their original owner.
    pub fn mark_batch_history_published(&self, batch_id: &StagingBatchId) -> Result<()> {
        let unleased = lock_index(&self.index)?.mark_batch_history_published(batch_id.as_str())?;
        remove_indexed_files(&self.root, &self.index, &unleased)?;
        Ok(())
    }

    /// Persist the complete add publication intent before mutating Git's index.
    pub fn create_publication_intent(
        &self,
        entries: &[PublicationIntentEntry],
    ) -> Result<PublicationIntentId> {
        let intent_id = new_publication_intent_id();
        let stored = entries
            .iter()
            .map(|entry| {
                (
                    entry.batch_id.as_str().to_owned(),
                    staging_path_bytes(&entry.path),
                    entry.expected_pointer_oid.clone(),
                    entry.previous_index_state.clone(),
                )
            })
            .collect::<Vec<_>>();
        lock_index(&self.index)?.create_publication_intent(intent_id.as_str(), &stored)?;
        Ok(intent_id)
    }

    /// Return every unresolved add publication intent for Git-aware recovery.
    pub fn unresolved_publication_intents(&self) -> Result<Vec<UnresolvedPublicationIntent>> {
        unresolved_publication_intents(&self.index)
    }

    /// Atomically publish every batch recorded by an add publication intent.
    pub fn publish_publication_intent(&self, intent_id: &PublicationIntentId) -> Result<()> {
        let unleased = lock_index(&self.index)?.publish_publication_intent(intent_id.as_str())?;
        remove_indexed_files(&self.root, &self.index, &unleased)?;
        Ok(())
    }

    /// Preserve caller-attested committed recipe roots before rolling back a native intent.
    pub fn preserve_publication_history(
        &self,
        intent_id: &PublicationIntentId,
        recipe_hashes: &[MerkleHash],
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<()> {
        preserve_publication_history(&self.root, &self.index, intent_id, recipe_hashes, cancel)
    }

    /// Atomically remove an unresolved intent and every open batch it owns.
    pub async fn rollback_publication_intent(
        &self,
        intent_id: &PublicationIntentId,
    ) -> Result<Vec<RetireStats>> {
        let unleased = lock_index(&self.index)?.rollback_publication_intent(intent_id.as_str())?;
        remove_indexed_files(&self.root, &self.index, &unleased)
    }

    /// Roll back one batch while preserving recipes leased by another path.
    pub async fn rollback_batch(&self, batch_id: &StagingBatchId) -> Result<Vec<RetireStats>> {
        let unleased = lock_index(&self.index)?.rollback_batch(batch_id.as_str())?;
        remove_indexed_files(&self.root, &self.index, &unleased)
    }

    /// Pin the exact published recipes read by one push.
    pub fn create_push_snapshot(
        &self,
        push_id: &str,
        recipes: &[crate::recipe::FileRecipe],
    ) -> Result<()> {
        lock_index(&self.index)?.create_push_snapshot(push_id, recipes)
    }

    /// Mark a recipe snapshot committed before local lease retirement.
    pub fn commit_push_snapshot(&self, push_id: &str) -> Result<()> {
        lock_index(&self.index)?.commit_push_snapshot(push_id)
    }

    /// Retire the exact recipe ownership pinned by one committed push snapshot.
    pub async fn retire_push_snapshot(&self, push_id: &str) -> Result<Vec<RetireStats>> {
        self.retire_push_snapshot_now(push_id)
    }

    fn retire_push_snapshot_now(&self, push_id: &str) -> Result<Vec<RetireStats>> {
        let unleased = lock_index(&self.index)?.retire_push_snapshot(push_id)?;
        remove_indexed_files(&self.root, &self.index, &unleased)
    }

    /// Remove a push recipe snapshot on success or failure.
    pub fn remove_push_snapshot(&self, push_id: &str) -> Result<()> {
        lock_index(&self.index)?.remove_push_snapshot(push_id)
    }

    /// Discard one failed push snapshot and reclaim ownership it alone pinned.
    #[expect(
        clippy::unused_async,
        reason = "async signature matches the push snapshot retirement API"
    )]
    pub async fn discard_open_push_snapshot(&self, push_id: &str) -> Result<Vec<RetireStats>> {
        self.discard_open_push_snapshot_now(push_id)
    }

    fn discard_open_push_snapshot_now(&self, push_id: &str) -> Result<Vec<RetireStats>> {
        let unleased = lock_index(&self.index)?.discard_open_push_snapshot(push_id)?;
        remove_indexed_files(&self.root, &self.index, &unleased)
    }

    /// Create a push-inflight marker file from a shared push handle.
    ///
    /// Push uses shared staging locks so multiple local pushes can read
    /// staged chunks concurrently. Markers prevent one successful push
    /// from retiring segment rows while another push is still packing
    /// from them.
    pub fn mark_push_inflight(&self, push_id: &str) -> Result<()> {
        // Shared push readers cannot reclaim snapshot-owned bytes while a
        // sibling may still be between marker creation and snapshot capture.
        // Exclusive retirement/clean consumes journals for stale markers.
        let _stale = mark_push_inflight_marker(&self.root, push_id)?;
        Ok(())
    }

    /// Remove a push-inflight marker. Removing a non-existent marker is a no-op.
    pub fn clear_push_inflight(&self, push_id: &str) -> Result<()> {
        clear_push_inflight_marker(&self.root, push_id)
    }

    /// Mark that this handle is retiring pushed staging rows.
    ///
    /// Returns `Ok(None)` when another push is already inflight. While
    /// the returned guard is alive, new push markers fail with
    /// [`StagingError::StagingLocked`] so they cannot start packing rows
    /// that cleanup is about to retire.
    pub fn begin_retirement(&self, push_id: &str) -> Result<Option<StagingRetirementGuard>> {
        let (guard, stale) = begin_retirement_marker(&self.root, push_id)?;
        if guard.is_some() {
            for stale_id in stale {
                self.discard_open_push_snapshot_now(&stale_id)?;
            }
        }
        Ok(guard)
    }

    /// Unlink segment files that have zero live chunks.
    ///
    /// Intended to run immediately after a successful push retires every
    /// pushed file's chunks: segments that backed those chunks are now
    /// unreferenced and their bytes reclaimable. Sealed segments use
    /// their id-named files; the healthy lone unsealed segment uses
    /// `current.seg`. Segments shared with other live files are left
    /// intact.
    ///
    /// Safe from a read-only handle: the `LOCK_SH` advisory flock blocks
    /// any concurrent `StagingArea` writer, and the index mutex
    /// serializes the SQL delete + unlink within this process. Does not
    /// run compaction (rewriting live bytes needs exclusive access).
    ///
    /// Returns `(segments_removed, bytes_reclaimed, chunks_reclaimed)`.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::Internal`] on `SQLite` failure or
    /// [`StagingError::Io`] on filesystem failure.
    pub fn sweep_orphans(&self) -> Result<(u64, u64, u64)> {
        let segments_dir = self.root.join("segments");
        let idx = lock_index(&self.index)?;

        let candidates = idx.sweep_candidates()?;
        let mut segments_removed: u64 = 0;
        let mut bytes_reclaimed: u64 = 0;
        let mut chunks_reclaimed: u64 = 0;

        for seg_id in &candidates {
            let (size_bytes, chunk_count) = idx.segment_info(*seg_id)?;

            let seg_path = segments_dir.join(format!("{seg_id:016x}.seg"));
            match std::fs::remove_file(&seg_path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // Already gone — still drop the index rows below.
                }
                Err(e) => return Err(e.into()),
            }

            idx.drop_segment(*seg_id)?;

            segments_removed += 1;
            bytes_reclaimed += size_bytes;
            chunks_reclaimed += chunk_count;
        }

        if let Some((seg_id, size_bytes, chunk_count)) = idx.abandoned_current_segment()? {
            let seg_path = segments_dir.join("current.seg");
            match std::fs::remove_file(&seg_path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // Already gone — still drop the index row below.
                }
                Err(e) => return Err(e.into()),
            }

            idx.drop_segment(seg_id)?;

            segments_removed += 1;
            bytes_reclaimed += size_bytes;
            chunks_reclaimed += chunk_count;
        }

        drop(idx);

        // fsync the segments directory after the batch unlink so the
        // removal survives a crash.
        if segments_removed > 0 {
            let dir_fd = File::open(&segments_dir)?;
            dir_fd.sync_all()?;
        }

        debug!(
            segments_removed,
            bytes_reclaimed, chunks_reclaimed, "sweep_orphans (read-only) complete"
        );

        Ok((segments_removed, bytes_reclaimed, chunks_reclaimed))
    }

    /// List push-inflight marker IDs.
    pub fn list_inflight(&self) -> Result<Vec<String>> {
        list_inflight_ids(&self.root)
    }

    /// Return a point-in-time snapshot of staging statistics.
    pub fn stats(&self) -> Result<stats::StagingStats> {
        let current_path = self.root.join("segments/current.seg");
        let current_segment_bytes = match std::fs::metadata(&current_path) {
            Ok(metadata) => metadata.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(error) => return Err(error.into()),
        };
        lock_index(&self.index)?.staging_stats(current_segment_bytes)
    }

    pub fn lifecycle_health(&self) -> Result<stats::StagingLifecycleHealth> {
        lock_index(&self.index)?.lifecycle_health()
    }

    /// Return add-time push-plan inventory for currently staged files.
    pub async fn push_plan_stats(
        &self,
        options: push_plan::PushPlanSummaryOptions,
    ) -> Result<push_plan::PushPlanStats> {
        let files = lock_index(&self.index)?.list_files_with_chunks()?;
        let mut stats = push_plan::new_push_plan_stats(options);
        let mut referenced_xorbs = HashSet::new();
        let mut referenced_indexed_xorbs = HashMap::new();

        for file in files {
            let file_hash = MerkleHash::from(file.file_hash);
            let plan = match self.load_file_push_plan(&file_hash).await {
                Ok(Some(plan)) => plan,
                Ok(None) => continue,
                Err(_) => {
                    stats.invalid_plan_files += 1;
                    continue;
                }
            };
            if !push_plan::accumulate_file_plan_for_hash(
                &self.root,
                &file_hash,
                &plan,
                options,
                &mut stats,
                &mut referenced_xorbs,
            )? {
                stats.invalid_plan_files += 1;
            } else {
                let recipe = lock_index(&self.index)?
                    .published_recipe_for_file(&file.file_hash)?
                    .ok_or_else(|| {
                        StagingError::StagingCorrupt(format!(
                            "push plan for file {} has no published recipe",
                            file_hash.hex()
                        ))
                    })?;
                stats.existing_chunks = stats
                    .existing_chunks
                    .checked_add(
                        lock_index(&self.index)?.recipe_remote_chunk_count(&recipe.hash())?,
                    )
                    .ok_or_else(|| {
                        StagingError::Internal(
                            "push-plan existing chunk count overflowed".to_owned(),
                        )
                    })?;
            }
            for planned_xorb in &plan.prepared_xorbs {
                let xorb_hash = planned_xorb.hash()?;
                referenced_indexed_xorbs.insert(
                    <[u8; 32]>::from(xorb_hash),
                    IndexedPreparedXorbStatsRef {
                        payload_hash: planned_xorb.payload_hash_bytes()?,
                        bytes: planned_xorb.bytes,
                    },
                );
            }
        }

        for row in lock_index(&self.index)?.raw_prepared_xorb_rows()? {
            stats.indexed_prepared_xorbs += 1;
            let Some(xorb_hash) = hash_blob_for_stats(&row.xorb_hash) else {
                stats.invalid_indexed_prepared_xorbs += 1;
                continue;
            };
            let Some(expected) = referenced_indexed_xorbs.get(&xorb_hash) else {
                stats.orphaned_indexed_prepared_xorbs += 1;
                continue;
            };
            let Some(payload_hash) = hash_blob_for_stats(&row.payload_hash) else {
                stats.invalid_indexed_prepared_xorbs += 1;
                continue;
            };
            let Ok(bytes) = u64::try_from(row.bytes) else {
                stats.invalid_indexed_prepared_xorbs += 1;
                continue;
            };
            if payload_hash != expected.payload_hash || bytes != expected.bytes {
                stats.invalid_indexed_prepared_xorbs += 1;
            }
        }
        push_plan::scan_stale_prepared_xorbs(&self.root, &referenced_xorbs, &mut stats)?;
        Ok(stats)
    }

    /// List all files in the staging index with per-file chunk breakdown.
    ///
    /// Returns one entry per registered file with committed/pending chunk
    /// counts and segment distribution. Useful for the desktop UI's
    /// staging area panel.
    pub fn list_files(&self) -> Result<Vec<index::StagedFileInfo>> {
        lock_index(&self.index)?.list_files_with_chunks()
    }

    /// Verify the staging index and every referenced chunk payload.
    ///
    /// Reads staged chunks through the normal segment readers, so CRC
    /// and Blake3 validation match the push path. Repeated chunk hashes
    /// are read once while every file reference is still size-checked.
    ///
    /// # Errors
    ///
    /// Returns [`StagingError::StagingCorrupt`] for inconsistent index
    /// metadata, or the same read/verification errors as
    /// [`Self::get_chunks_batch`] for corrupt segment bytes.
    pub async fn verify(&self) -> Result<StagingVerifyStats> {
        let files = self.list_files()?;
        let mut summary = StagingVerifyStats {
            files_checked: u64::try_from(files.len())
                .map_err(|_| StagingError::Internal("too many staged files to count".to_owned()))?,
            ..StagingVerifyStats::default()
        };
        let mut expected_size_by_hash: HashMap<MerkleHash, u64> = HashMap::new();

        for file in files {
            let file_hash = MerkleHash::from(file.file_hash);
            let chunks = self.chunks_for_file_with_sizes(&file_hash)?;
            let mut file_bytes = 0u64;

            for (chunk_hash, size) in &chunks {
                file_bytes = file_bytes.checked_add(*size).ok_or_else(|| {
                    StagingError::StagingCorrupt(format!(
                        "file {} staged chunk sizes overflow",
                        file_hash.hex()
                    ))
                })?;
                summary.chunk_refs_checked =
                    summary.chunk_refs_checked.checked_add(1).ok_or_else(|| {
                        StagingError::Internal(
                            "too many staged chunk references to count".to_owned(),
                        )
                    })?;

                if let Some(previous_size) = expected_size_by_hash.get(chunk_hash) {
                    if *previous_size != *size {
                        return Err(StagingError::StagingCorrupt(format!(
                            "chunk {} has inconsistent staged sizes: {previous_size} and {}",
                            chunk_hash.hex(),
                            size
                        )));
                    }
                    continue;
                }

                expected_size_by_hash.insert(*chunk_hash, *size);
            }

            if file_bytes != file.total_bytes {
                return Err(StagingError::StagingCorrupt(format!(
                    "file {} staged chunks total {file_bytes} bytes, expected {}",
                    file_hash.hex(),
                    file.total_bytes
                )));
            }
            self.verify_file_reconstruction_from_chunks(&file_hash, file.total_bytes, &chunks)
                .await?;
        }

        summary.unique_chunks_checked =
            u64::try_from(expected_size_by_hash.len()).map_err(|_| {
                StagingError::Internal("too many unique staged chunks to count".to_owned())
            })?;
        for size in expected_size_by_hash.values() {
            summary.bytes_checked = summary.bytes_checked.checked_add(*size).ok_or_else(|| {
                StagingError::Internal("too many staged bytes to count".to_owned())
            })?;
        }

        Ok(summary)
    }

    /// Verify that one staged file reconstructs to `file_hash`.
    ///
    /// This is the push-path guard for index corruption that leaves
    /// individual chunk hashes valid but orders or associates them under
    /// the wrong file. It reads through the normal segment readers so
    /// per-chunk CRC and Blake3 checks still apply.
    pub async fn verify_file_reconstruction(
        &self,
        file_hash: &MerkleHash,
        expected_size: u64,
    ) -> Result<()> {
        let chunks = self.chunks_for_file_with_sizes(file_hash)?;
        self.verify_file_reconstruction_from_chunks(file_hash, expected_size, &chunks)
            .await?;
        Ok(())
    }

    pub async fn verify_file_reconstruction_from_chunks(
        &self,
        file_hash: &MerkleHash,
        expected_size: u64,
        chunks: &[(MerkleHash, u64)],
    ) -> Result<u64> {
        let mut hasher = blake3::Hasher::new();
        let mut bytes_checked = 0u64;

        for batch in chunks.chunks(VERIFY_BATCH_CHUNKS) {
            self.verify_file_chunk_batch(batch, &mut hasher, &mut bytes_checked)
                .await?;
        }

        if bytes_checked != expected_size {
            return Err(StagingError::StagingCorrupt(format!(
                "file {} staged chunks total {bytes_checked} bytes, expected {expected_size}",
                file_hash.hex()
            )));
        }

        let actual_hash = MerkleHash::from(*hasher.finalize().as_bytes());
        if actual_hash != *file_hash {
            return Err(StagingError::StagingCorrupt(format!(
                "staged chunks for file {} reconstruct to {}",
                file_hash.hex(),
                actual_hash.hex()
            )));
        }

        Ok(bytes_checked)
    }

    async fn verify_file_chunk_batch(
        &self,
        batch: &[(MerkleHash, u64)],
        hasher: &mut blake3::Hasher,
        bytes_checked: &mut u64,
    ) -> Result<()> {
        let hashes: Vec<MerkleHash> = batch.iter().map(|(hash, _)| *hash).collect();
        let payloads = self.get_chunks_batch(&hashes).await?;

        for ((expected_hash, expected_size), (actual_hash, data)) in batch.iter().zip(payloads) {
            if actual_hash != *expected_hash {
                return Err(StagingError::StagingCorrupt(format!(
                    "verification read chunk {}, expected {}",
                    actual_hash.hex(),
                    expected_hash.hex()
                )));
            }
            let actual_size = u64::try_from(data.len()).map_err(|_| {
                StagingError::Internal("staged payload is too large to count".to_owned())
            })?;
            if actual_size != *expected_size {
                return Err(StagingError::StagingCorrupt(format!(
                    "chunk {} size mismatch: index says {expected_size} bytes, segment has {actual_size} bytes",
                    expected_hash.hex()
                )));
            }
            *bytes_checked = bytes_checked.checked_add(actual_size).ok_or_else(|| {
                StagingError::Internal("too many staged bytes to count".to_owned())
            })?;
            hasher.update(data.as_ref());
        }

        Ok(())
    }

    /// Path to the staging root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Attach shared metrics counters.
    pub fn set_metrics<M>(&mut self, metrics: Arc<M>)
    where
        M: StagingMetrics + 'static,
    {
        self.metrics = Some(metrics);
    }
}

/// Determine if a staged chunk can be passed through to the xorb without
/// re-compression.
///
/// Returns the compressed payload (without the staging header) if the
/// staged chunk was compressed at `target_level`, or `None` if transcoding
/// is needed (level mismatch or raw chunk).
///
/// Retained from v1 for the packer layer; will be revisited when
/// compression moves into the segment format.
#[must_use]
pub fn try_passthrough(raw_staged: &[u8], target_level: i32) -> Option<&[u8]> {
    // Magic bytes identifying a zstd-compressed staging chunk.
    const STAGING_COMPRESSED_MAGIC: &[u8; 4] = b"ZSTG";
    // Length of the staging compression header: 4-byte magic + 1-byte level.
    const STAGING_HEADER_LEN: usize = 5;

    if raw_staged.len() <= STAGING_HEADER_LEN || raw_staged[..4] != *STAGING_COMPRESSED_MAGIC {
        return None;
    }
    let staged_level = i32::from(raw_staged[4]);
    if staged_level == target_level {
        Some(&raw_staged[STAGING_HEADER_LEN..])
    } else {
        warn!(
            staged_level,
            target_level, "staging/xorb compression level mismatch, transcoding"
        );
        None
    }
}

/// Scale a compression ratio (0.0–1.0) to an integer suitable for the
/// `staging_compression_ratio` metrics counter (multiplied by 1000).
#[must_use]
pub fn ratio_to_metric(ratio: f64) -> u64 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "ratio is in [0.0, 1.0], so ratio*1000 fits in u64"
    )]
    let scaled = (ratio * 1000.0) as u64;
    scaled
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod batch_diagnostic_tests;
