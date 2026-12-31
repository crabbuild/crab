pub(crate) use crab_server_cell_protocol::catalog::Partition;
use serde_json::Value;

use super::application::{MutationResult, Transaction};
use super::{Error, Result};

pub(crate) mod snapshot;
pub(crate) mod transaction;

pub(super) use crab_server_cell_protocol::bindings::{
    CATALOG_CLASS as CLASS, CATALOG_NAMESPACE as NAMESPACE,
};
const IDENTITY: &str = "catalog/v1/partition";
const REVISION: &str = "catalog/v1/revision";

#[cfg(test)]
mod tests;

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
