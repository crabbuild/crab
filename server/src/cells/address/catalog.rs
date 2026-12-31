use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

use super::{Error, Result};

pub(crate) const SHARD_COUNT: u16 = 64;
pub(crate) const ROW_SHARDS: u16 = 16;
const INDEX_SHARDS: u16 = 64;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Partition {
    Snapshot(u16),
    Rows(u16),
    Names(u16),
    Prefixes(u16),
    Decisions(u16),
}

impl Partition {
    pub(crate) fn is_transactional(self) -> bool {
        matches!(
            self,
            Self::Rows(_) | Self::Names(_) | Self::Prefixes(_) | Self::Decisions(_)
        )
    }

    pub(crate) fn valid(self) -> bool {
        match self {
            Self::Snapshot(index) => (1..=SHARD_COUNT).contains(&index),
            Self::Rows(index) => index <= ROW_SHARDS,
            Self::Names(index) | Self::Prefixes(index) | Self::Decisions(index) => {
                index < INDEX_SHARDS
            }
        }
    }

    pub(super) fn parse(name: &str) -> Result<Self> {
        let Some((kind, index)) = name.split_once('-') else {
            return Err(Error::Invalid("catalog partition address is invalid"));
        };
        let index = index
            .parse::<u16>()
            .map_err(|_| Error::Invalid("catalog partition address is invalid"))?;
        let partition = match kind {
            "snapshot" => Self::Snapshot(index),
            "rows" => Self::Rows(index),
            "names" => Self::Names(index),
            "prefixes" => Self::Prefixes(index),
            "decisions" => Self::Decisions(index),
            _ => return Err(Error::Invalid("catalog partition address is invalid")),
        };
        if !partition.valid() || partition.to_string() != name {
            return Err(Error::Invalid("catalog partition address is invalid"));
        }
        Ok(partition)
    }
}

impl fmt::Display for Partition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Snapshot(index) => write!(f, "snapshot-{index:04}"),
            Self::Rows(index) => write!(f, "rows-{index:04}"),
            Self::Names(index) => write!(f, "names-{index:04}"),
            Self::Prefixes(index) => write!(f, "prefixes-{index:04}"),
            Self::Decisions(index) => write!(f, "decisions-{index:04}"),
        }
    }
}

impl Partition {
    pub(crate) fn rows(repository: Uuid) -> Self {
        Self::Rows(1 + index("crab catalog rows v2", repository.as_bytes(), ROW_SHARDS))
    }

    pub(crate) fn names(name: &str) -> Self {
        Self::Names(index(
            "crab catalog names v2",
            name.as_bytes(),
            INDEX_SHARDS,
        ))
    }

    pub(crate) fn prefixes(prefix: &str) -> Self {
        let root = prefix.split('/').next().unwrap_or_default();
        Self::Prefixes(index(
            "crab catalog prefixes v2",
            root.as_bytes(),
            INDEX_SHARDS,
        ))
    }

    pub(crate) fn decision(id: Uuid) -> Self {
        Self::Decisions(index(
            "crab catalog decisions v2",
            id.as_bytes(),
            INDEX_SHARDS,
        ))
    }
}

fn index(domain: &str, key: &[u8], shards: u16) -> u16 {
    let digest = blake3::derive_key(domain, key);
    u16::from_be_bytes([digest[0], digest[1]]) % shards
}
