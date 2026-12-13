//! Mount metadata registry (`~/.crab/mounts/mounts.json`).
//!
//! Tracks active mounts so that Crab commands can discover and manage running
//! mount processes.
//!
//! ## Locking protocol
//!
//! Advisory file locking (`flock`) on a separate `mounts.json.lock` file
//! protects against races between concurrent writers. All public functions
//! (`add_entry`, `remove_entry`, `list_entries`) acquire this lock before
//! reading or writing the data file. `write_entries` uses atomic rename
//! (write to `.tmp`, then rename) so torn writes are never observable even
//! if a reader bypasses the lock. External consumers must use the public API
//! or acquire the same lock file to ensure consistency.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::core::error::{CrabError, Result};

// ---------------------------------------------------------------------------
// Mount entry
// ---------------------------------------------------------------------------

/// A single entry in the mounts registry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MountEntry {
    /// Local path where the virtual filesystem is mounted.
    pub mountpoint: String,
    /// Source repository (remote URL or local path).
    pub source: String,
    /// Git ref being tracked (e.g. `refs/heads/main`).
    #[serde(rename = "ref")]
    pub git_ref: String,
    /// PID of the background mount process.
    pub pid: u32,
    /// ISO 8601 timestamp when the mount was started.
    pub start_time: String,
    /// Whether the mount is read-only.
    pub read_only: bool,
    /// Human-friendly name for this mount.
    pub name: String,
    /// Backend that owns the running mount process, such as `nfs` or `fuse`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// Path to backend helper logs, when the mount runs through a helper.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    /// Local control endpoint for backend-agnostic mount operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_endpoint: Option<String>,
}

impl MountEntry {
    fn same_owner(&self, other: &Self) -> bool {
        self.mountpoint == other.mountpoint
            && self.pid == other.pid
            && self.start_time == other.start_time
            && self.control_endpoint == other.control_endpoint
    }
}

// ---------------------------------------------------------------------------
// Registry path
// ---------------------------------------------------------------------------

/// Return the path to `~/.crab/mounts/mounts.json`.
pub fn registry_path() -> Result<PathBuf> {
    let home = std::env::var("HOME").map_err(|_| CrabError::Configuration {
        key: "HOME environment variable not set".into(),
        origin: "mounts_registry".into(),
    })?;
    Ok(PathBuf::from(home)
        .join(".crab")
        .join("mounts")
        .join("mounts.json"))
}

/// Return the path to `mounts.json` given a custom base directory.
///
/// Useful for testing without touching the real home directory.
pub fn registry_path_in(base_dir: &Path) -> PathBuf {
    base_dir.join("mounts.json")
}

// ---------------------------------------------------------------------------
// Read / write with file locking
// ---------------------------------------------------------------------------

/// Read all mount entries from the registry file.
///
/// Returns an empty vec if the file does not exist.
pub fn read_entries(path: &Path) -> Result<Vec<MountEntry>> {
    if !path.exists() {
        return Ok(Vec::new());
    }

    let content = fs::read_to_string(path).map_err(|e| {
        CrabError::Internal(format!(
            "failed to read mounts registry at {}: {e}",
            path.display()
        ))
    })?;

    if content.trim().is_empty() {
        return Ok(Vec::new());
    }

    let entries: Vec<MountEntry> = serde_json::from_str(&content).map_err(|e| {
        CrabError::Internal(format!(
            "failed to parse mounts registry at {}: {e}",
            path.display()
        ))
    })?;

    Ok(entries)
}

/// Write mount entries to the registry file atomically.
///
/// Writes to a temporary file first, then renames to avoid partial writes.
fn write_entries(path: &Path, entries: &[MountEntry]) -> Result<()> {
    // Ensure parent directory exists.
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            CrabError::Internal(format!(
                "failed to create mounts registry directory {}: {e}",
                parent.display()
            ))
        })?;
        #[cfg(unix)]
        secure_registry_dir(parent)?;
    }

    let json = serde_json::to_string_pretty(entries)
        .map_err(|e| CrabError::Internal(format!("failed to serialize mounts registry: {e}")))?;

    // Write to a temp file in the same directory, then rename for atomicity.
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, json.as_bytes()).map_err(|e| {
        CrabError::Internal(format!(
            "failed to write temp mounts registry at {}: {e}",
            tmp_path.display()
        ))
    })?;
    #[cfg(unix)]
    secure_registry_file(&tmp_path)?;

    fs::rename(&tmp_path, path).map_err(|e| {
        CrabError::Internal(format!(
            "failed to rename temp mounts registry to {}: {e}",
            path.display()
        ))
    })?;
    #[cfg(unix)]
    secure_registry_file(path)?;

    Ok(())
}

#[cfg(unix)]
fn secure_registry_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(CrabError::Io)
}

#[cfg(unix)]
fn secure_registry_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(CrabError::Io)
}

/// Acquire an advisory lock on the registry file for exclusive access.
///
/// Returns the lock file handle which must be held for the duration of
/// the read-modify-write operation. The lock is released when the handle
/// is dropped.
#[cfg(unix)]
fn acquire_lock(path: &Path) -> Result<File> {
    let lock_path = path.with_extension("json.lock");

    // Ensure parent directory exists.
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent).map_err(CrabError::Io)?;
        secure_registry_dir(parent)?;
    }

    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| {
            CrabError::Internal(format!(
                "failed to open lock file {}: {e}",
                lock_path.display()
            ))
        })?;
    secure_registry_file(&lock_path)?;

    // SAFETY: flock with LOCK_EX is safe on a valid file descriptor.
    let ret = unsafe { libc::flock(std::os::unix::io::AsRawFd::as_raw_fd(&file), libc::LOCK_EX) };
    if ret != 0 {
        return Err(CrabError::Io(std::io::Error::last_os_error()));
    }

    Ok(file)
}

#[cfg(not(unix))]
fn acquire_lock(path: &Path) -> Result<File> {
    // On non-Unix platforms, skip locking (best-effort).
    let lock_path = path.with_extension("json.lock");
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent).map_err(CrabError::Io)?;
    }
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| {
            CrabError::Internal(format!(
                "failed to open lock file {}: {e}",
                lock_path.display()
            ))
        })
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Add a mount entry to the registry.
///
/// Acquires a file lock, reads existing entries, appends the new entry,
/// and writes back atomically. If an entry with the same mountpoint
/// already exists, it is replaced.
pub fn add_entry(path: &Path, entry: MountEntry) -> Result<()> {
    let _lock = acquire_lock(path)?;

    let mut entries = read_entries(path)?;

    // Remove any existing entry for the same mountpoint.
    entries.retain(|e| e.mountpoint != entry.mountpoint);

    debug!(
        mountpoint = %entry.mountpoint,
        pid = entry.pid,
        "adding mount entry to registry"
    );

    entries.push(entry);
    write_entries(path, &entries)?;

    Ok(())
}

/// Remove a mount entry by mountpoint.
///
/// Returns `true` if an entry was removed, `false` if not found.
pub fn remove_entry(path: &Path, mountpoint: &str) -> Result<bool> {
    let _lock = acquire_lock(path)?;

    let mut entries = read_entries(path)?;
    let original_len = entries.len();
    entries.retain(|e| e.mountpoint != mountpoint);

    if entries.len() == original_len {
        return Ok(false);
    }

    debug!(mountpoint = %mountpoint, "removed mount entry from registry");
    write_entries(path, &entries)?;

    Ok(true)
}

/// Remove a mount entry only if its original owner still matches.
pub fn remove_owned_entry(path: &Path, owner: &MountEntry) -> Result<bool> {
    let _lock = acquire_lock(path)?;
    let mut entries = read_entries(path)?;
    let original_len = entries.len();
    // A new helper can reuse the mountpoint while an old shutdown is draining.
    // Ref and other view metadata may change without changing the live owner.
    entries.retain(|entry| !entry.same_owner(owner));
    if entries.len() == original_len {
        return Ok(false);
    }
    write_entries(path, &entries)?;
    Ok(true)
}

/// Attach helper logs only while the captured mount owner still matches.
pub fn set_owned_log_path(path: &Path, owner: &MountEntry, log_path: &Path) -> Result<bool> {
    let _lock = acquire_lock(path)?;
    let mut entries = read_entries(path)?;
    let Some(entry) = entries.iter_mut().find(|entry| entry.same_owner(owner)) else {
        return Ok(false);
    };
    entry.log_path = Some(log_path.display().to_string());
    write_entries(path, &entries)?;
    Ok(true)
}

/// Remove a mount entry by PID.
///
/// Returns `true` if an entry was removed, `false` if not found.
pub fn remove_entry_by_pid(path: &Path, pid: u32) -> Result<bool> {
    let _lock = acquire_lock(path)?;

    let mut entries = read_entries(path)?;
    let original_len = entries.len();
    entries.retain(|e| e.pid != pid);

    if entries.len() == original_len {
        return Ok(false);
    }

    debug!(pid = pid, "removed mount entry by PID from registry");
    write_entries(path, &entries)?;

    Ok(true)
}

/// List all entries in the registry.
pub fn list_entries(path: &Path) -> Result<Vec<MountEntry>> {
    let _lock = acquire_lock(path)?;
    read_entries(path)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Derive a human-friendly name from a source URL or path.
///
/// Takes the last path component of the source. For example:
/// - `crab://bucket/ml-models` → `ml-models`
/// - `/home/user/my-repo` → `my-repo`
/// - `s3://bucket/org/data` → `data`
pub fn derive_name_from_source(source: &str) -> String {
    // Strip trailing slashes.
    let trimmed = source.trim_end_matches('/');

    // Try to extract the last path component after `://`.
    if let Some((_scheme, path)) = trimmed.split_once("://") {
        path.rsplit('/').next().unwrap_or(path).to_owned()
    } else {
        // Local path — use the last component.
        Path::new(trimmed)
            .file_name()
            .map_or_else(|| trimmed.to_owned(), |n| n.to_string_lossy().into_owned())
    }
}

/// Returns the current UTC time with whole-second precision.
///
/// Returns an error for a clock before the Unix epoch or beyond year 9999.
pub fn now_iso8601() -> std::result::Result<String, crab_types::time::TimestampError> {
    let duration = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map_err(crab_types::time::TimestampError::BeforeEpoch)?;
    format_unix_timestamp(duration.as_secs())
}

/// Formats Unix seconds as RFC 3339 UTC, rejecting dates beyond year 9999.
pub fn format_unix_timestamp(
    secs: u64,
) -> std::result::Result<String, crab_types::time::TimestampError> {
    let millis = secs
        .checked_mul(1000)
        .ok_or(crab_types::time::TimestampError::OutOfRange)?;
    let mut timestamp = crab_types::time::from_epoch_millis(millis)?;
    // The checked formatter guarantees a four-digit year and millisecond suffix.
    // Mount display uses whole seconds without a second calendar implementation.
    timestamp.truncate(19);
    timestamp.push('Z');
    Ok(timestamp)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
#[path = "mounts_registry_tests.rs"]
mod tests;
