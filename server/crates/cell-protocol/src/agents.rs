use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::InvalidAddress;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub struct Key {
    pub repository: Uuid,
    pub session: Uuid,
}

impl Key {
    pub fn name(self) -> String {
        format!("{}:{}", self.repository, self.session)
    }

    pub(super) fn parse(name: &str) -> Result<Self, InvalidAddress> {
        let invalid = || InvalidAddress("invalid AgentSession address");
        let (repository, session) = name.split_once(':').ok_or_else(invalid)?;
        let key = Self {
            repository: Uuid::parse_str(repository).map_err(|_| invalid())?,
            session: Uuid::parse_str(session).map_err(|_| invalid())?,
        };
        if key.repository.is_nil() || key.session.is_nil() || key.name() != name {
            return Err(invalid());
        }
        Ok(key)
    }
}
