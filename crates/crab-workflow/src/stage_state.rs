//! Stage lifecycle state machine.
//!
//! The state machine is the source of truth for what a stage has durably
//! committed. Integer journal tags are append-only: once a variant has a tag,
//! it keeps it so persisted journals stay readable across upgrades.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Every observable state a stage passes through between resolution and commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StageState {
    Resolving,
    Resolved,
    CacheChecked,
    Running,
    Produced,
    Hashed,
    Staged,
    EntryWritten,
    RefPublished,
    LockfileUpdated,
    Committed,
    Failed,
    Aborted,
}

const LEGAL_TRANSITIONS: &[(StageState, StageState)] = {
    use StageState::*;
    &[
        (Resolving, Resolved),
        (Resolving, Failed),
        (Resolving, Aborted),
        (Resolved, CacheChecked),
        (Resolved, Failed),
        (Resolved, Aborted),
        (CacheChecked, Running),
        (CacheChecked, Produced),
        (CacheChecked, Failed),
        (CacheChecked, Aborted),
        (Running, Produced),
        (Running, Failed),
        (Running, Aborted),
        (Produced, Hashed),
        (Produced, Failed),
        (Produced, Aborted),
        (Hashed, Staged),
        (Hashed, Failed),
        (Hashed, Aborted),
        (Staged, EntryWritten),
        (Staged, Failed),
        (Staged, Aborted),
        (EntryWritten, RefPublished),
        (EntryWritten, Failed),
        (EntryWritten, Aborted),
        (RefPublished, LockfileUpdated),
        (RefPublished, Failed),
        (RefPublished, Aborted),
        (LockfileUpdated, Committed),
        (LockfileUpdated, Failed),
        (LockfileUpdated, Aborted),
    ]
};

impl StageState {
    /// Returns whether `next` is a legal successor of this state.
    pub fn can_transition_to(self, next: StageState) -> bool {
        LEGAL_TRANSITIONS
            .iter()
            .any(|&(from, to)| from == self && to == next)
    }

    /// Stable `u8` tag used for the SQL journal column.
    pub fn sql_tag(self) -> u8 {
        match self {
            StageState::Resolving => 0,
            StageState::Resolved => 1,
            StageState::CacheChecked => 2,
            StageState::Running => 3,
            StageState::Produced => 4,
            StageState::Hashed => 5,
            StageState::Staged => 6,
            StageState::EntryWritten => 7,
            StageState::RefPublished => 8,
            StageState::LockfileUpdated => 9,
            StageState::Committed => 10,
            StageState::Failed => 11,
            StageState::Aborted => 12,
        }
    }

    /// Inverse of [`StageState::sql_tag`].
    pub fn from_sql_tag(tag: u8) -> Option<StageState> {
        Some(match tag {
            0 => StageState::Resolving,
            1 => StageState::Resolved,
            2 => StageState::CacheChecked,
            3 => StageState::Running,
            4 => StageState::Produced,
            5 => StageState::Hashed,
            6 => StageState::Staged,
            7 => StageState::EntryWritten,
            8 => StageState::RefPublished,
            9 => StageState::LockfileUpdated,
            10 => StageState::Committed,
            11 => StageState::Failed,
            12 => StageState::Aborted,
            _ => return None,
        })
    }

    /// All variants, in definition order.
    pub const ALL: &'static [StageState] = &[
        StageState::Resolving,
        StageState::Resolved,
        StageState::CacheChecked,
        StageState::Running,
        StageState::Produced,
        StageState::Hashed,
        StageState::Staged,
        StageState::EntryWritten,
        StageState::RefPublished,
        StageState::LockfileUpdated,
        StageState::Committed,
        StageState::Failed,
        StageState::Aborted,
    ];
}

impl fmt::Display for StageState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            StageState::Resolving => "Resolving",
            StageState::Resolved => "Resolved",
            StageState::CacheChecked => "CacheChecked",
            StageState::Running => "Running",
            StageState::Produced => "Produced",
            StageState::Hashed => "Hashed",
            StageState::Staged => "Staged",
            StageState::EntryWritten => "EntryWritten",
            StageState::RefPublished => "RefPublished",
            StageState::LockfileUpdated => "LockfileUpdated",
            StageState::Committed => "Committed",
            StageState::Failed => "Failed",
            StageState::Aborted => "Aborted",
        };
        f.write_str(name)
    }
}

#[cfg(test)]
#[path = "stage_state_tests.rs"]
mod tests;
