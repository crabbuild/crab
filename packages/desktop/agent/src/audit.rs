//! Best-effort audit logging for destructive operations.
//!
//! Appends one JSON line per mutation to `~/.crab/desktop/audit.jsonl`.
//! Errors are logged but never propagated — the audit log must not
//! block or fail the operation it records.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;

/// A single audit log entry serialized as one JSON line.
#[derive(Debug, Serialize, Deserialize)]
pub struct AuditEntry {
    /// ISO 8601 timestamp of the event.
    pub timestamp: String,
    /// Short action identifier (e.g. "worktree_add", "worktree_remove").
    pub action: String,
    /// Arbitrary structured details about the action.
    pub details: Value,
}

/// Append an audit entry to `~/.crab/desktop/audit.jsonl`.
///
/// Best-effort: errors are logged at `warn` level but never returned
/// to the caller. The audit log must not interfere with the operation
/// being audited.
pub fn log_entry(action: &str, details: Value) {
    let entry = AuditEntry {
        timestamp: Utc::now().to_rfc3339(),
        action: action.to_owned(),
        details,
    };

    if let Err(e) = append_entry(&entry) {
        warn!(
            action = %entry.action,
            error = %e,
            "failed to write audit log entry (non-fatal)"
        );
    }
}

/// Internal: serialize and append the entry to the audit file.
fn append_entry(entry: &AuditEntry) -> std::io::Result<()> {
    use std::io::Write;

    let path = audit_log_path()?;

    // Ensure parent directory exists.
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut line =
        serde_json::to_vec(entry).map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    line.push(b'\n');

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    file.write_all(&line)?;

    Ok(())
}

/// Resolve the audit log path: `~/.crab/desktop/audit.jsonl`.
fn audit_log_path() -> std::io::Result<std::path::PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "home directory not found")
    })?;
    Ok(home.join(".crab").join("desktop").join("audit.jsonl"))
}

#[cfg(test)]
#[path = "audit_tests.rs"]
mod tests;
