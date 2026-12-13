//! Experiment identifier contract.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

use crate::{Result, WorkflowError};

/// Content-addressed identifier for an experiment.
///
/// Wraps a UUIDv7 so the canonical string form sorts chronologically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExperimentId(pub Uuid);

impl ExperimentId {
    /// Generate a fresh UUIDv7 identifier.
    #[must_use]
    pub fn new_v7() -> Self {
        Self(Uuid::now_v7())
    }

    /// Borrow the underlying UUID.
    #[must_use]
    pub fn as_uuid(&self) -> &Uuid {
        &self.0
    }
}

impl fmt::Display for ExperimentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0.hyphenated(), f)
    }
}

impl FromStr for ExperimentId {
    type Err = WorkflowError;

    fn from_str(s: &str) -> Result<Self> {
        if s.chars().any(|c| c.is_ascii_uppercase()) {
            return Err(WorkflowError::ExperimentIdInvalid {
                raw: s.to_owned(),
                reason: "experiment id must be lowercase hyphenated UUID",
            });
        }

        let uuid = Uuid::parse_str(s).map_err(|_| WorkflowError::ExperimentIdInvalid {
            raw: s.to_owned(),
            reason: "experiment id is not a valid UUID",
        })?;

        if uuid.get_version_num() != 7 {
            return Err(WorkflowError::ExperimentIdInvalid {
                raw: s.to_owned(),
                reason: "experiment id must be UUIDv7",
            });
        }

        Ok(Self(uuid))
    }
}

impl Serialize for ExperimentId {
    fn serialize<S>(&self, ser: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        ser.collect_str(&self.0.hyphenated())
    }
}

impl<'de> Deserialize<'de> for ExperimentId {
    fn deserialize<D>(de: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(de)?;
        Self::from_str(&raw).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
#[path = "experiment_id_tests.rs"]
mod tests;
