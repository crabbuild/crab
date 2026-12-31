use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Error, Result};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Key {
    pub repository: Uuid,
    pub run: Uuid,
    pub attempt: u32,
}

impl Key {
    // The HTTP API uses UUIDs. The Actions context needs the same identity
    // as a decimal string, without truncation or another durable counter.
    pub(crate) fn run_id(self) -> String {
        self.run.as_u128().to_string()
    }

    pub(crate) fn name(self) -> String {
        format!("{}:{}:{}", self.repository, self.run, self.attempt)
    }

    pub(super) fn parse(name: &str) -> Result<Self> {
        let invalid = Error::Invalid("Invalid ActionRun identity");
        let mut parts = name.split(':');
        let mut uuid = || {
            parts
                .next()
                .and_then(|id| Uuid::parse_str(id).ok())
                .filter(|id| !id.is_nil())
                .ok_or(Error::Invalid("Invalid ActionRun ID"))
        };
        let key = Self {
            repository: uuid()?,
            run: uuid()?,
            attempt: parts
                .next()
                .and_then(|v| v.parse().ok())
                .filter(|n| *n > 0)
                .ok_or(invalid)?,
        };
        if key.name() != name {
            return Err(Error::Invalid("Noncanonical ActionRun identity"));
        }
        Ok(key)
    }
}
