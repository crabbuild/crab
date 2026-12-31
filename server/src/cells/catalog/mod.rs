use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::application::{MutationResult, Transaction};
use super::{Error, Result};

pub(crate) mod snapshot;
pub(crate) mod transaction;

pub(in crate::cells) const CLASS: &str = "CatalogPartition";
pub(in crate::cells) const NAMESPACE: &str = "CATALOG_PARTITIONS";
const IDENTITY: &str = "catalog/v1/partition";
const REVISION: &str = "catalog/v1/revision";

#[cfg(test)]
mod tests;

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
    pub(super) fn is_transactional(self) -> bool {
        matches!(
            self,
            Self::Rows(_) | Self::Names(_) | Self::Prefixes(_) | Self::Decisions(_)
        )
    }

    fn valid(self) -> bool {
        match self {
            Self::Snapshot(index) => (1..=snapshot::SHARD_COUNT).contains(&index),
            Self::Rows(index) => index <= transaction::ROW_SHARDS,
            Self::Names(index) | Self::Prefixes(index) | Self::Decisions(index) => {
                index < transaction::INDEX_SHARDS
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

fn advance(version: u64) -> Result<u64> {
    version
        .checked_add(1)
        .filter(|value| *value <= crate::app::MAX_NUMBER)
        .ok_or(Error::Invalid("catalog revision is exhausted"))
}

pub(super) fn revision(context: &Transaction<'_>) -> Result<u64> {
    Ok(context.document(REVISION)?.unwrap_or(0))
}

fn bump_revision(context: &Transaction<'_>) -> Result<()> {
    context.put_document(REVISION, &advance(revision(context)?)?)
}

pub(super) fn initialize(
    context: &Transaction<'_>,
    partition: Partition,
    create: bool,
    mutation: bool,
) -> Result<()> {
    if !partition.valid() {
        return Err(Error::Invalid("catalog partition address is invalid"));
    }
    match context.document::<Partition>(IDENTITY)? {
        Some(actual) if actual == partition => Ok(()),
        Some(_) => Err(Error::Invalid(
            "catalog Cell identity disagrees with its address",
        )),
        None if create => {
            context.install_schema(include_str!("schema.sql"))?;
            context.put_document(IDENTITY, &partition)
        }
        None if mutation => Err(Error::NotInitialized),
        None => Ok(()),
    }
}

// Snapshot and transaction partitions share a wire class, including the
// SweepPages command invoked as part of a transaction.
super::operation::register! {
    Read;
    transaction::ReadView => "catalog.transaction.read_view",
    transaction::ReadDecision => "catalog.transaction.read_decision",
    snapshot::ReadPages => "catalog.snapshot.read_pages",
    snapshot::ReadAudit => "catalog.snapshot.read_audit",
}
super::operation::register! {
    Mutation;
    transaction::Save => "catalog.transaction.save",
    transaction::Prepare => "catalog.transaction.prepare",
    transaction::Settle => "catalog.transaction.settle",
    transaction::Decide => "catalog.transaction.decide",
    snapshot::PutPages => "catalog.snapshot.put_pages",
    snapshot::SealAudit => "catalog.snapshot.seal_audit",
    snapshot::SweepPages => "catalog.snapshot.sweep_pages",
}

pub(super) fn dispatch_read(
    context: &mut Transaction<'_>,
    partition: Partition,
    operation: u32,
    input: Value,
) -> Result<Value> {
    if partition.is_transactional() {
        transaction::dispatch_read(context, partition, operation, input)
    } else {
        snapshot::dispatch_read(context, partition, operation, input)
    }
}

pub(super) fn dispatch_mutation(
    context: &mut Transaction<'_>,
    partition: Partition,
    operation: u32,
    input: Value,
) -> Result<MutationResult<Value>> {
    if partition.is_transactional() {
        transaction::dispatch_mutation(context, partition, operation, input)
    } else {
        snapshot::dispatch_mutation(context, partition, operation, input)
    }
}
