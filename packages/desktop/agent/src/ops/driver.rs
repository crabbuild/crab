//! Core types and persistence for resumable git operations.
//!
//! An [`OpRecord`] captures the full state of a merge, rebase, or
//! cherry-pick so the UI can resume after a crash without leaving the
//! repository in a half-finished state.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{AgentError, Result};

// ---------------------------------------------------------------------------
// Domain types
// ---------------------------------------------------------------------------

/// Strategy for a merge operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeStrategy {
    MergeCommit,
    Squash,
    FastForwardOnly,
}

/// Action for a single commit in an interactive rebase todo list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TodoAction {
    Pick,
    Reword,
    Squash,
    Fixup,
    Drop,
    Exec(String),
}

/// One entry in the interactive rebase todo list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub sha: String,
    pub action: TodoAction,
    pub subject: String,
}

/// The operation being performed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Op {
    Merge {
        from: String,
        into: String,
        strategy: MergeStrategy,
        message: Option<String>,
    },
    Rebase {
        onto: String,
        branch: String,
        todo: Option<Vec<TodoItem>>,
    },
    CherryPick {
        shas: Vec<String>,
        target: String,
    },
}

/// Lifecycle state of an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpState {
    InProgress,
    Paused,
    Done,
    Aborted,
}

/// A persisted record of a single merge / rebase / cherry-pick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpRecord {
    pub id: Uuid,
    pub op: Op,
    pub state: OpState,
    pub created_at: DateTime<Utc>,
    pub paused_reason: Option<String>,
}

// ---------------------------------------------------------------------------
// State transitions
// ---------------------------------------------------------------------------

impl OpRecord {
    /// Transition to a new state, validating the move is legal.
    ///
    /// Legal transitions:
    /// - InProgress → Paused, Done, Aborted
    /// - Paused → InProgress, Aborted
    /// - Done → (terminal — no transitions)
    /// - Aborted → (terminal — no transitions)
    pub fn transition(&mut self, new_state: OpState, reason: Option<String>) -> Result<()> {
        let allowed = match self.state {
            OpState::InProgress => matches!(
                new_state,
                OpState::Paused | OpState::Done | OpState::Aborted
            ),
            OpState::Paused => {
                matches!(new_state, OpState::InProgress | OpState::Aborted)
            }
            OpState::Done | OpState::Aborted => false,
        };

        if !allowed {
            return Err(AgentError::Other(format!(
                "illegal op state transition: {:?} → {:?}",
                self.state, new_state
            )));
        }

        self.state = new_state;
        self.paused_reason = reason;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------

/// Returns the canonical ops directory for a repository working tree.
pub fn ops_dir_for_repo(work_dir: &Path) -> PathBuf {
    work_dir.join(".crab").join("desktop").join("ops")
}

impl OpRecord {
    /// Serialize this record to `<ops_dir>/<id>.json`.
    pub fn save(&self, ops_dir: &Path) -> Result<()> {
        std::fs::create_dir_all(ops_dir)?;
        let path = ops_dir.join(format!("{}.json", self.id));
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(&path, json)?;
        Ok(())
    }

    /// Deserialize an `OpRecord` from a JSON file.
    pub fn load(path: &Path) -> Result<Self> {
        let data = std::fs::read_to_string(path)?;
        let record: Self = serde_json::from_str(&data)?;
        Ok(record)
    }

    /// Remove this record's file from the ops directory.
    pub fn delete(&self, ops_dir: &Path) -> Result<()> {
        let path = ops_dir.join(format!("{}.json", self.id));
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
        Ok(())
    }
}

/// Load all `OpRecord` files from the given ops directory.
///
/// Returns an empty vec if the directory does not exist.
pub fn load_all(ops_dir: &Path) -> Result<Vec<OpRecord>> {
    if !ops_dir.exists() {
        return Ok(Vec::new());
    }

    let mut records = Vec::new();
    for entry in std::fs::read_dir(ops_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            let record = OpRecord::load(&path)?;
            records.push(record);
        }
    }
    Ok(records)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "driver_tests.rs"]
mod tests;
