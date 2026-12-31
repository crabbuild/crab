//! Durable billing ledger and payer capacity commands.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{
    Error, Result,
    application::{Mutation, MutationResult, Read, SqlValue, Transaction},
};

pub(crate) mod assets;
#[cfg(test)]
pub(super) mod batch;
pub(crate) mod checkout;
pub(crate) mod collection;
pub(crate) mod custody;
pub(crate) mod delivery_review;
mod egress;
pub(crate) mod history;
pub(crate) mod inventory;
pub(crate) mod ledger;
pub(crate) mod lfs;
pub(crate) mod lifecycle;
pub(crate) mod meter;
pub(crate) mod payload;
pub(crate) mod payments;
pub(crate) mod physical;
pub(crate) mod publication;
pub(crate) mod retention;
pub(crate) mod review;
pub(crate) mod roots;
pub(crate) mod service;
pub(crate) mod settlement;
pub(crate) mod sources;
mod uploads;
pub(crate) mod usage;
pub(crate) mod webhooks;

pub(crate) use egress::{ImportEgress, ReserveEgress, SetEgress, Window};
pub(crate) use uploads::{ConfigureUploads, Release, Reserve, Resize, Ticket};

pub(super) use crab_server_cell_protocol::bindings::{
    BILLING_CLASS as CLASS, BILLING_NAMESPACE as NAMESPACE,
};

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
    if create
        && context
            .query(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='billing_deliveries'",
                &[],
            )?
            .rows
            .is_empty()
    {
        context.install_schema(include_str!("meter.sql"))?;
        context.install_schema(include_str!("settlement.sql"))?;
        context.install_schema(include_str!("physical.sql"))?;
        context.install_schema(include_str!("lifecycle.sql"))?;
        context.install_schema(include_str!("review.sql"))?;
    }
    if create
        && context
            .query(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='billing_git_frontiers'",
                &[],
            )?
            .rows
            .is_empty()
    {
        context.install_schema(include_str!("publication.sql"))?;
        context.install_schema(include_str!("assets.sql"))?;
        context.install_schema(include_str!("roots.sql"))?;
        context.install_schema(include_str!("payload.sql"))?;
    }
    if create
        && context
            .query(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='billing_history_jobs'",
                &[],
            )?
            .rows
            .is_empty()
    {
        context.install_schema(include_str!("history.sql"))?;
    }
    if create
        && context
            .query(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='billing_inventory'",
                &[],
            )?
            .rows
            .is_empty()
    {
        context.install_schema(include_str!("inventory.sql"))?;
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

super::operation::dispatch! {
    Read dispatch_read, "unknown billing query";
    delivery_review::Lookup => "billing.delivery_review.lookup",
    delivery_review::Ready => "billing.delivery_review.ready",
    retention::Intervals => "billing.retention.intervals",
    sources::Lookup => "billing.sources.lookup",
    sources::Ready => "billing.sources.ready",
    sources::Ages => "billing.sources.ages",
    settlement::Binding => "billing.settlement.binding",
    settlement::Revision => "billing.settlement.revision",
    settlement::History => "billing.settlement.history",
    #[cfg(test)]
    settlement::HasBalance => "billing.settlement.has_balance",
    settlement::Open => "billing.settlement.open",
    #[cfg(test)]
    lfs::Status => "billing.lfs.status",
    lfs::Protected => "billing.lfs.protected",
    lfs::Due => "billing.lfs.due",
    physical::Completed => "billing.physical.completed",
    assets::Tail => "billing.assets.tail",
    assets::Receipts => "billing.assets.receipts",
    assets::Clocks => "billing.assets.clocks",
    assets::Position => "billing.assets.position",
    assets::Intervals => "billing.assets.intervals",
    payments::Startup => "billing.payments.startup",
    roots::Part => "billing.roots.part",
    roots::Lookup => "billing.roots.lookup",
    #[cfg(test)]
    payload::Steps => "billing.payload.steps",
    payload::Page => "billing.payload.page",
    payload::Linked => "billing.payload.linked",
    payload::Equivalent => "billing.payload.equivalent",
    assets::Objects => "billing.assets.objects",
    assets::Equivalent => "billing.assets.equivalent",
    payload::AppliedRoot => "billing.payload.applied_root",
    payload::Pending => "billing.payload.pending",
    payload::Clocks => "billing.payload.clocks",
    payload::Heads => "billing.payload.heads",
    history::Imported => "billing.history.imported",
    history::Lookup => "billing.history.lookup",
    history::Applied => "billing.history.applied",
    publication::Imported => "billing.publication.imported",
    publication::Manifest => "billing.publication.manifest",
    publication::Contents => "billing.publication.contents",
    publication::Lookup => "billing.publication.lookup",
    publication::Position => "billing.publication.position",
    physical::Balance => "billing.physical.balance",
    physical::Pending => "billing.physical.pending",
    physical::Held => "billing.physical.held",
    review::Lookup => "billing.review.lookup",
    review::Due => "billing.review.due",
    service::Payers => "billing.service.payers",
    inventory::Lookup => "billing.inventory.lookup",
    inventory::List => "billing.inventory.list",
    inventory::Handoff => "billing.inventory.handoff",
    inventory::Pending => "billing.inventory.pending",
    lifecycle::List => "billing.lifecycle.list",
    lifecycle::Departed => "billing.lifecycle.departed",
    lifecycle::Head => "billing.lifecycle.head",
    lifecycle::Replay => "billing.lifecycle.replay",
    settlement::Due => "billing.settlement.due",
    collection::Hold => "billing.collection.hold",
    collection::Lookup => "billing.collection.lookup",
    collection::Latest => "billing.collection.latest",
    collection::Pending => "billing.collection.pending",
    collection::Due => "billing.collection.due",
    usage::Attempts => "billing.usage.attempts",
    usage::History => "billing.usage.history",
    usage::Measure => "billing.usage.measure",
    usage::Pending => "billing.usage.pending",
    payments::Attempts => "billing.payments.attempts",
    service::Status => "billing.service.status",
    service::Expired => "billing.service.expired",
    service::Qualification => "billing.service.qualification",
    service::Next => "billing.service.next",
    #[cfg(test)]
    service::Inspect => "billing.service.inspect",
    checkout::ByPayer => "billing.checkout.by_payer",
    checkout::BySession => "billing.checkout.by_session",
    webhooks::InspectQueue => "billing.webhooks.inspect_queue",
    #[cfg(test)]
    webhooks::Receipts => "billing.webhooks.receipts",
    ledger::Verify => "billing.ledger.verify",
    ledger::Current => "billing.ledger.current",
    custody::Outstanding => "billing.custody.outstanding",
    custody::Sessions => "billing.custody.sessions",
    Window => "billing.window",
    Inspect => "billing.inspect",
}

super::operation::dispatch! {
    Mutation dispatch_command, "unknown billing command";
    retention::Project => "billing.retention.project",
    sources::Finish => "billing.sources.finish",
    settlement::Note => "billing.settlement.note",
    settlement::Apply => "billing.settlement.apply",
    settlement::Claim => "billing.settlement.claim",
    collection::SetHold => "billing.collection.set_hold",
    collection::Claim => "billing.collection.claim",
    collection::Update => "billing.collection.update",
    #[cfg(test)]
    collection::Schedule => "billing.collection.schedule",
    meter::Admit => "billing.meter.admit",
    meter::Checkpoint => "billing.meter.checkpoint",
    meter::Fence => "billing.meter.fence",
    meter::Waive => "billing.meter.waive",
    meter::Observe => "billing.meter.observe",
    #[cfg(test)]
    physical::BlockRelease => "billing.physical.block_release",
    #[cfg(test)]
    lfs::Age => "billing.lfs.age",
    lfs::Expire => "billing.lfs.expire",
    physical::SetLimit => "billing.physical.set_limit",
    #[cfg(test)]
    publication::Backdate => "billing.publication.backdate",
    publication::FinishImport => "billing.publication.finish_import",
    assets::Capture => "billing.assets.capture",
    assets::Seed => "billing.assets.seed",
    assets::Apply => "billing.assets.apply",
    roots::Stage => "billing.roots.stage",
    roots::Prepare => "billing.roots.prepare",
    roots::Resolve => "billing.roots.resolve",
    payload::Stage => "billing.payload.stage",
    payload::Begin => "billing.payload.begin",
    payload::Publish => "billing.payload.publish",
    payload::Fork => "billing.payload.fork",
    payload::Import => "billing.payload.import",
    assets::Fork => "billing.assets.fork",
    payload::SaveHeads => "billing.payload.save_heads",
    history::Update => "billing.history.update",
    history::Mark => "billing.history.mark",
    publication::Stage => "billing.publication.stage",
    publication::Seal => "billing.publication.seal",
    publication::Record => "billing.publication.record",
    physical::Apply => "billing.physical.apply",
    physical::Transfer => "billing.physical.transfer",
    #[cfg(test)]
    lifecycle::Backdate => "billing.lifecycle.backdate",
    review::Submit => "billing.review.submit",
    review::Claim => "billing.review.claim",
    inventory::Import => "billing.inventory.import",
    inventory::Update => "billing.inventory.update",
    inventory::Transfer => "billing.inventory.transfer",
    lifecycle::Advance => "billing.lifecycle.advance",
    meter::Import => "billing.meter.import",
    delivery_review::Approve => "billing.delivery_review.approve",
    delivery_review::Freeze => "billing.delivery_review.freeze",
    delivery_review::Published => "billing.delivery_review.published",
    payments::Import => "billing.payments.import",
    service::Approve => "billing.service.approve",
    service::Claim => "billing.service.claim",
    service::Activate => "billing.service.activate",
    service::Cancel => "billing.service.cancel",
    service::Import => "billing.service.import",
    #[cfg(test)]
    service::Fixture => "billing.service.fixture",
    checkout::Apply => "billing.checkout.apply",
    checkout::Import => "billing.checkout.import",
    checkout::Claim => "billing.checkout.claim",
    ledger::Begin => "billing.ledger.begin",
    ledger::Append => "billing.ledger.append",
    ledger::Publish => "billing.ledger.publish",
    ledger::Prune => "billing.ledger.prune",
    payments::Provision => "billing.payments.provision",
    payments::BindMerchant => "billing.payments.bind_merchant",
    webhooks::RecordEvent => "billing.webhooks.record_event",
    webhooks::Import => "billing.webhooks.import",
    webhooks::Claim => "billing.webhooks.claim",
    webhooks::Finish => "billing.webhooks.finish",
    payments::Seal => "billing.payments.seal",
    payments::Reconcile => "billing.payments.reconcile",
    payments::Journal => "billing.payments.journal",
    custody::Multipart => "billing.custody.multipart",
    custody::Recover => "billing.custody.recover",
    custody::ImportUploads => "billing.custody.import_uploads",
    ImportEgress => "billing.import_egress",
    SetEgress => "billing.set_egress",
    ReserveEgress => "billing.reserve_egress",
    ConfigureUploads => "billing.configure_uploads",
    Reserve => "billing.reserve",
    Resize => "billing.resize",
    Release => "billing.release",
}

pub(in crate::cells) fn dispatch_mutation(
    context: &mut Transaction<'_>,
    operation: u32,
    input: Value,
) -> Result<MutationResult<Value>> {
    let result = dispatch_command(context, operation, input)?;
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
