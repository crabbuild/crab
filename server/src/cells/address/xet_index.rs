use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

use super::{Error, Result};

pub(crate) type Hash = [u8; 32];
const PREFIX_BITS: u8 = 4;
const GLOBAL_PREFIX_BITS: u8 = 6;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(deny_unknown_fields)]
pub(crate) struct Partition {
    repository: Uuid,
    bits: u8,
    prefix: u32,
}

impl Partition {
    pub(crate) fn directory(repository: Uuid) -> Self {
        Self {
            repository,
            bits: 0,
            prefix: 0,
        }
    }

    pub(crate) fn for_key(repository: Uuid, key: &Hash) -> Self {
        Self {
            repository,
            bits: PREFIX_BITS,
            prefix: prefix(key, PREFIX_BITS),
        }
    }

    pub(crate) fn data_partitions(repository: Uuid) -> impl Iterator<Item = Self> {
        (0..(1 << PREFIX_BITS)).map(move |prefix| Self {
            repository,
            bits: PREFIX_BITS,
            prefix,
        })
    }

    pub(super) fn parse(path: &str) -> Result<Self> {
        let invalid = || Error::Invalid("invalid Xet index partition");
        let mut parts = path.split('/');
        let repository = parts
            .next()
            .and_then(|value| Uuid::try_parse(value).ok())
            .ok_or_else(invalid)?;
        let bits = parts
            .next()
            .and_then(|value| value.parse::<u8>().ok())
            .ok_or_else(invalid)?;
        let prefix = parts
            .next()
            .and_then(|value| u32::from_str_radix(value, 16).ok())
            .ok_or_else(invalid)?;
        let partition = Self {
            repository,
            bits,
            prefix,
        };
        if !partition.valid() || partition.to_string() != path {
            return Err(invalid());
        }
        Ok(partition)
    }

    pub(crate) fn is_directory(self) -> bool {
        self.bits == 0
    }

    pub(crate) fn repository(self) -> Uuid {
        self.repository
    }

    pub(crate) fn valid(self) -> bool {
        (!self.repository.is_nil() || self.shared())
            && self.bits <= 32
            && u64::from(self.prefix) < (1_u64 << self.bits)
    }

    pub(crate) fn contains(self, key: &Hash) -> bool {
        self.bits != 0 && self.prefix == prefix(key, self.bits)
    }
}

fn prefix(hash: &Hash, bits: u8) -> u32 {
    let [first, second, third, fourth, ..] = *hash;
    u32::from_be_bytes([first, second, third, fourth]) >> (32 - bits)
}

impl fmt::Display for Partition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}/{:08x}", self.repository, self.bits, self.prefix)
    }
}

impl Partition {
    pub(crate) fn candidates(hash: &Hash) -> Self {
        Self {
            repository: Uuid::nil(),
            bits: GLOBAL_PREFIX_BITS,
            prefix: prefix(hash, GLOBAL_PREFIX_BITS),
        }
    }

    pub(crate) fn shared(self) -> bool {
        self.repository.is_nil() && self.bits == GLOBAL_PREFIX_BITS
    }
}
