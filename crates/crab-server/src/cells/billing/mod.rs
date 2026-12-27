//! Durable billing ledger and payer capacity commands.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{
    Error, Result,
    application::{
        Mutation, MutationResult, Read, SqlValue, Transaction, invoke_mutation, invoke_read,
    },
};

#[cfg(test)]
pub(super) mod batch;
pub(crate) mod checkout;
pub(crate) mod custody;
mod egress;
pub(crate) mod ledger;
pub(crate) mod payments;
pub(crate) mod service;
mod uploads;
pub(crate) mod webhooks;

pub(crate) use egress::{ImportEgress, ReserveEgress, SetEgress, Window};
pub(crate) use uploads::{ConfigureUploads, Release, Reserve, Resize, Ticket};

pub(in crate::cells) const CLASS: &str = "Billing";
pub(in crate::cells) const NAMESPACE: &str = "BILLING";

pub(in crate::cells) fn initialize(context: &Transaction<'_>, create: bool) -> Result<()> {
    let exists = context.query(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='billing_identity'",
        &[],
    )?;
    if exists.rows.is_empty() {
        if !create {
            return Err(Error::NotInitialized);
        }
        context.install_schema(include_str!("schema.sql"))?;
        context.query(
            "INSERT INTO billing_identity(singleton, format) VALUES (1, 1)",
            &[],
        )?;
    }
    let rows = context.query("SELECT format FROM billing_identity WHERE singleton=1", &[])?;
    match rows.rows.first().map(Vec::as_slice) {
        Some([SqlValue::Integer(1)]) => {}
        _ => return Err(Error::SchemaUnavailable),
    }
    // A staged ledger can already hold acknowledged events. Upgrade it
    // in the initialization transaction without discarding those receipts.
    if create
        && context
            .query(
                "SELECT 1 FROM sqlite_master WHERE type='index' AND name='billing_due'",
                &[],
            )?
            .rows
            .is_empty()
    {
        context.install_schema(include_str!("custody.sql"))?;
        context.install_schema(
            "ALTER TABLE billing_import ADD COLUMN traffic_ready INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE billing_events ADD COLUMN retry_ms INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE billing_events ADD COLUMN claim BLOB;
             CREATE INDEX billing_due ON billing_events(retry_ms) WHERE processed=0;",
        )?;
    }
    if create
        && context
            .query(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='billing_checkout'",
                &[],
            )?
            .rows
            .is_empty()
    {
        context.install_schema(include_str!("checkout.sql"))?;
    }
    if create
        && context
            .query(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='billing_deployment'",
                &[],
            )?
            .rows
            .is_empty()
    {
        context.install_schema(include_str!("service.sql"))?;
    }
    Ok(())
}

fn key(payer: Uuid) -> Result<SqlValue> {
    if payer.is_nil() {
        return Err(Error::Invalid("missing billing payer"));
    }
    Ok(SqlValue::Blob(payer.as_bytes().to_vec()))
}

pub(crate) struct Inspect;

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Capacity {
    pub bytes_per_second: Option<i64>,
    pub max_concurrent: Option<i64>,
    pub staging_bytes: Option<i64>,
    pub active: i64,
    pub reserved: i64,
    pub stored: i64,
}

impl Read for Inspect {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 1;
    type Input = Uuid;
    type Output = Capacity;

    fn execute(context: &mut Transaction<'_>, payer: Uuid) -> Result<Capacity> {
        let result = context.query(
            "SELECT bytes_per_second, max_concurrent, staging_bytes,
             (SELECT count(*) FROM billing_uploads WHERE organization=?1 AND stored=0),
             (SELECT coalesce(sum(reserved_bytes),0) FROM billing_uploads WHERE organization=?1 AND stored=1),
             (SELECT coalesce(sum(reserved_bytes),0) FROM billing_uploads WHERE organization=?1)
             FROM (SELECT ?1 AS organization) LEFT JOIN billing_payers USING(organization)",
            &[key(payer)?],
        )?;
        let Some(
            [
                rate,
                slots,
                bytes,
                SqlValue::Integer(active),
                SqlValue::Integer(stored),
                SqlValue::Integer(reserved),
            ],
        ) = result.rows.first().map(Vec::as_slice)
        else {
            return Err(Error::Invalid("billing capacity missing"));
        };
        let limit = |value: &SqlValue| match value {
            SqlValue::Null => Ok(None),
            SqlValue::Integer(n) if *n > 0 => Ok(Some(*n)),
            _ => Err(Error::Invalid("invalid billing capacity")),
        };
        Ok(Capacity {
            bytes_per_second: limit(rate)?,
            max_concurrent: limit(slots)?,
            staging_bytes: limit(bytes)?,
            active: *active,
            reserved: *reserved,
            stored: *stored,
        })
    }
}

pub(in crate::cells) fn dispatch_read(
    context: &mut Transaction<'_>,
    operation: u32,
    input: Value,
) -> Result<Value> {
    match operation {
        payments::Attempts::ID => invoke_read::<payments::Attempts>(context, input),
        service::Status::ID => invoke_read::<service::Status>(context, input),
        service::Expired::ID => invoke_read::<service::Expired>(context, input),
        service::Qualification::ID => invoke_read::<service::Qualification>(context, input),
        service::Next::ID => invoke_read::<service::Next>(context, input),
        #[cfg(test)]
        service::Inspect::ID => invoke_read::<service::Inspect>(context, input),
        checkout::ByPayer::ID => invoke_read::<checkout::ByPayer>(context, input),
        checkout::BySession::ID => invoke_read::<checkout::BySession>(context, input),
        webhooks::InspectQueue::ID => invoke_read::<webhooks::InspectQueue>(context, input),
        #[cfg(test)]
        webhooks::Receipts::ID => invoke_read::<webhooks::Receipts>(context, input),
        ledger::Verify::ID => invoke_read::<ledger::Verify>(context, input),
        ledger::Current::ID => invoke_read::<ledger::Current>(context, input),
        custody::Outstanding::ID => invoke_read::<custody::Outstanding>(context, input),
        custody::Sessions::ID => invoke_read::<custody::Sessions>(context, input),
        Window::ID => invoke_read::<Window>(context, input),
        Inspect::ID => invoke_read::<Inspect>(context, input),
        _ => Err(Error::Invalid("unknown billing query")),
    }
}

pub(in crate::cells) fn dispatch_mutation(
    context: &mut Transaction<'_>,
    operation: u32,
    input: Value,
) -> Result<MutationResult<Value>> {
    let result = match operation {
        payments::Import::ID => invoke_mutation::<payments::Import>(context, input),
        service::Approve::ID => invoke_mutation::<service::Approve>(context, input),
        service::Claim::ID => invoke_mutation::<service::Claim>(context, input),
        service::Activate::ID => invoke_mutation::<service::Activate>(context, input),
        service::Cancel::ID => invoke_mutation::<service::Cancel>(context, input),
        service::Projected::ID => invoke_mutation::<service::Projected>(context, input),
        service::Import::ID => invoke_mutation::<service::Import>(context, input),
        #[cfg(test)]
        service::Fixture::ID => invoke_mutation::<service::Fixture>(context, input),
        checkout::Apply::ID => invoke_mutation::<checkout::Apply>(context, input),
        checkout::Import::ID => invoke_mutation::<checkout::Import>(context, input),
        checkout::Claim::ID => invoke_mutation::<checkout::Claim>(context, input),
        ledger::Begin::ID => invoke_mutation::<ledger::Begin>(context, input),
        ledger::Append::ID => invoke_mutation::<ledger::Append>(context, input),
        ledger::Publish::ID => invoke_mutation::<ledger::Publish>(context, input),
        ledger::Prune::ID => invoke_mutation::<ledger::Prune>(context, input),
        payments::BindMerchant::ID => invoke_mutation::<payments::BindMerchant>(context, input),
        webhooks::RecordEvent::ID => invoke_mutation::<webhooks::RecordEvent>(context, input),
        webhooks::Import::ID => invoke_mutation::<webhooks::Import>(context, input),
        webhooks::Claim::ID => invoke_mutation::<webhooks::Claim>(context, input),
        webhooks::Finish::ID => invoke_mutation::<webhooks::Finish>(context, input),
        payments::Seal::ID => invoke_mutation::<payments::Seal>(context, input),
        payments::Reconcile::ID => invoke_mutation::<payments::Reconcile>(context, input),
        payments::Journal::ID => invoke_mutation::<payments::Journal>(context, input),
        custody::Multipart::ID => invoke_mutation::<custody::Multipart>(context, input),
        custody::Recover::ID => invoke_mutation::<custody::Recover>(context, input),
        custody::ImportUploads::ID => invoke_mutation::<custody::ImportUploads>(context, input),
        ImportEgress::ID => invoke_mutation::<ImportEgress>(context, input),
        SetEgress::ID => invoke_mutation::<SetEgress>(context, input),
        ReserveEgress::ID => invoke_mutation::<ReserveEgress>(context, input),
        ConfigureUploads::ID => invoke_mutation::<ConfigureUploads>(context, input),
        Reserve::ID => invoke_mutation::<Reserve>(context, input),
        Resize::ID => invoke_mutation::<Resize>(context, input),
        Release::ID => invoke_mutation::<Release>(context, input),
        _ => Err(Error::Invalid("unknown billing command")),
    }?;
    if matches!(result, MutationResult::Success(_)) {
        context.query(
            "UPDATE billing_identity SET app_revision=app_revision+1 WHERE singleton=1",
            &[],
        )?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests;
