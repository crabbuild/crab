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
        delivery_review::Lookup::ID => invoke_read::<delivery_review::Lookup>(context, input),
        delivery_review::Ready::ID => invoke_read::<delivery_review::Ready>(context, input),
        retention::Intervals::ID => invoke_read::<retention::Intervals>(context, input),
        sources::Lookup::ID => invoke_read::<sources::Lookup>(context, input),
        sources::Ready::ID => invoke_read::<sources::Ready>(context, input),
        sources::Ages::ID => invoke_read::<sources::Ages>(context, input),
        settlement::Binding::ID => invoke_read::<settlement::Binding>(context, input),
        settlement::Revision::ID => invoke_read::<settlement::Revision>(context, input),
        settlement::History::ID => invoke_read::<settlement::History>(context, input),
        #[cfg(test)]
        settlement::HasBalance::ID => invoke_read::<settlement::HasBalance>(context, input),
        settlement::Open::ID => invoke_read::<settlement::Open>(context, input),
        #[cfg(test)]
        lfs::Status::ID => invoke_read::<lfs::Status>(context, input),
        lfs::Protected::ID => invoke_read::<lfs::Protected>(context, input),
        lfs::Due::ID => invoke_read::<lfs::Due>(context, input),
        physical::Completed::ID => invoke_read::<physical::Completed>(context, input),
        assets::Tail::ID => invoke_read::<assets::Tail>(context, input),
        assets::Receipts::ID => invoke_read::<assets::Receipts>(context, input),
        assets::Clocks::ID => invoke_read::<assets::Clocks>(context, input),
        assets::Position::ID => invoke_read::<assets::Position>(context, input),
        assets::Intervals::ID => invoke_read::<assets::Intervals>(context, input),
        payments::Startup::ID => invoke_read::<payments::Startup>(context, input),
        roots::Part::ID => invoke_read::<roots::Part>(context, input),
        roots::Lookup::ID => invoke_read::<roots::Lookup>(context, input),
        #[cfg(test)]
        payload::Steps::ID => invoke_read::<payload::Steps>(context, input),
        payload::Page::ID => invoke_read::<payload::Page>(context, input),
        payload::Linked::ID => invoke_read::<payload::Linked>(context, input),
        payload::Equivalent::ID => invoke_read::<payload::Equivalent>(context, input),
        assets::Objects::ID => invoke_read::<assets::Objects>(context, input),
        assets::Equivalent::ID => invoke_read::<assets::Equivalent>(context, input),
        payload::AppliedRoot::ID => invoke_read::<payload::AppliedRoot>(context, input),
        payload::Pending::ID => invoke_read::<payload::Pending>(context, input),
        payload::Clocks::ID => invoke_read::<payload::Clocks>(context, input),
        payload::Heads::ID => invoke_read::<payload::Heads>(context, input),
        history::Imported::ID => invoke_read::<history::Imported>(context, input),
        history::Lookup::ID => invoke_read::<history::Lookup>(context, input),
        history::Applied::ID => invoke_read::<history::Applied>(context, input),
        publication::Imported::ID => invoke_read::<publication::Imported>(context, input),
        publication::Manifest::ID => invoke_read::<publication::Manifest>(context, input),
        publication::Contents::ID => invoke_read::<publication::Contents>(context, input),
        publication::Lookup::ID => invoke_read::<publication::Lookup>(context, input),
        publication::Position::ID => invoke_read::<publication::Position>(context, input),
        physical::Balance::ID => invoke_read::<physical::Balance>(context, input),
        physical::Pending::ID => invoke_read::<physical::Pending>(context, input),
        physical::Held::ID => invoke_read::<physical::Held>(context, input),
        review::Lookup::ID => invoke_read::<review::Lookup>(context, input),
        review::Due::ID => invoke_read::<review::Due>(context, input),
        service::Payers::ID => invoke_read::<service::Payers>(context, input),
        inventory::Lookup::ID => invoke_read::<inventory::Lookup>(context, input),
        inventory::List::ID => invoke_read::<inventory::List>(context, input),
        inventory::Handoff::ID => invoke_read::<inventory::Handoff>(context, input),
        inventory::Pending::ID => invoke_read::<inventory::Pending>(context, input),
        lifecycle::List::ID => invoke_read::<lifecycle::List>(context, input),
        lifecycle::Departed::ID => invoke_read::<lifecycle::Departed>(context, input),
        lifecycle::Head::ID => invoke_read::<lifecycle::Head>(context, input),
        lifecycle::Replay::ID => invoke_read::<lifecycle::Replay>(context, input),
        settlement::Due::ID => invoke_read::<settlement::Due>(context, input),
        collection::Hold::ID => invoke_read::<collection::Hold>(context, input),
        collection::Lookup::ID => invoke_read::<collection::Lookup>(context, input),
        collection::Latest::ID => invoke_read::<collection::Latest>(context, input),
        collection::Pending::ID => invoke_read::<collection::Pending>(context, input),
        collection::Due::ID => invoke_read::<collection::Due>(context, input),
        usage::Attempts::ID => invoke_read::<usage::Attempts>(context, input),
        usage::History::ID => invoke_read::<usage::History>(context, input),
        usage::Measure::ID => invoke_read::<usage::Measure>(context, input),
        usage::Pending::ID => invoke_read::<usage::Pending>(context, input),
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
        retention::Project::ID => invoke_mutation::<retention::Project>(context, input),
        sources::Finish::ID => invoke_mutation::<sources::Finish>(context, input),
        settlement::Note::ID => invoke_mutation::<settlement::Note>(context, input),
        settlement::Apply::ID => invoke_mutation::<settlement::Apply>(context, input),
        settlement::Claim::ID => invoke_mutation::<settlement::Claim>(context, input),
        collection::SetHold::ID => invoke_mutation::<collection::SetHold>(context, input),
        collection::Claim::ID => invoke_mutation::<collection::Claim>(context, input),
        collection::Update::ID => invoke_mutation::<collection::Update>(context, input),
        #[cfg(test)]
        collection::Schedule::ID => invoke_mutation::<collection::Schedule>(context, input),
        meter::Admit::ID => invoke_mutation::<meter::Admit>(context, input),
        meter::Checkpoint::ID => invoke_mutation::<meter::Checkpoint>(context, input),
        meter::Fence::ID => invoke_mutation::<meter::Fence>(context, input),
        meter::Waive::ID => invoke_mutation::<meter::Waive>(context, input),
        meter::Observe::ID => invoke_mutation::<meter::Observe>(context, input),
        #[cfg(test)]
        physical::BlockRelease::ID => invoke_mutation::<physical::BlockRelease>(context, input),
        #[cfg(test)]
        lfs::Age::ID => invoke_mutation::<lfs::Age>(context, input),
        lfs::Expire::ID => invoke_mutation::<lfs::Expire>(context, input),
        physical::SetLimit::ID => invoke_mutation::<physical::SetLimit>(context, input),
        #[cfg(test)]
        publication::Backdate::ID => invoke_mutation::<publication::Backdate>(context, input),
        publication::FinishImport::ID => {
            invoke_mutation::<publication::FinishImport>(context, input)
        }
        assets::Capture::ID => invoke_mutation::<assets::Capture>(context, input),
        assets::Seed::ID => invoke_mutation::<assets::Seed>(context, input),
        assets::Apply::ID => invoke_mutation::<assets::Apply>(context, input),
        roots::Stage::ID => invoke_mutation::<roots::Stage>(context, input),
        roots::Prepare::ID => invoke_mutation::<roots::Prepare>(context, input),
        roots::Resolve::ID => invoke_mutation::<roots::Resolve>(context, input),
        payload::Stage::ID => invoke_mutation::<payload::Stage>(context, input),
        payload::Begin::ID => invoke_mutation::<payload::Begin>(context, input),
        payload::Publish::ID => invoke_mutation::<payload::Publish>(context, input),
        payload::Fork::ID => invoke_mutation::<payload::Fork>(context, input),
        payload::Import::ID => invoke_mutation::<payload::Import>(context, input),
        assets::Fork::ID => invoke_mutation::<assets::Fork>(context, input),
        payload::SaveHeads::ID => invoke_mutation::<payload::SaveHeads>(context, input),
        history::Update::ID => invoke_mutation::<history::Update>(context, input),
        history::Mark::ID => invoke_mutation::<history::Mark>(context, input),
        publication::Stage::ID => invoke_mutation::<publication::Stage>(context, input),
        publication::Seal::ID => invoke_mutation::<publication::Seal>(context, input),
        publication::Record::ID => invoke_mutation::<publication::Record>(context, input),
        physical::Apply::ID => invoke_mutation::<physical::Apply>(context, input),
        physical::Transfer::ID => invoke_mutation::<physical::Transfer>(context, input),
        #[cfg(test)]
        lifecycle::Backdate::ID => invoke_mutation::<lifecycle::Backdate>(context, input),
        review::Submit::ID => invoke_mutation::<review::Submit>(context, input),
        review::Claim::ID => invoke_mutation::<review::Claim>(context, input),
        inventory::Import::ID => invoke_mutation::<inventory::Import>(context, input),
        inventory::Update::ID => invoke_mutation::<inventory::Update>(context, input),
        inventory::Transfer::ID => invoke_mutation::<inventory::Transfer>(context, input),
        lifecycle::Advance::ID => invoke_mutation::<lifecycle::Advance>(context, input),
        meter::Import::ID => invoke_mutation::<meter::Import>(context, input),
        delivery_review::Approve::ID => invoke_mutation::<delivery_review::Approve>(context, input),
        delivery_review::Freeze::ID => invoke_mutation::<delivery_review::Freeze>(context, input),
        delivery_review::Published::ID => {
            invoke_mutation::<delivery_review::Published>(context, input)
        }
        payments::Import::ID => invoke_mutation::<payments::Import>(context, input),
        service::Approve::ID => invoke_mutation::<service::Approve>(context, input),
        service::Claim::ID => invoke_mutation::<service::Claim>(context, input),
        service::Activate::ID => invoke_mutation::<service::Activate>(context, input),
        service::Cancel::ID => invoke_mutation::<service::Cancel>(context, input),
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
        payments::Provision::ID => invoke_mutation::<payments::Provision>(context, input),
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
