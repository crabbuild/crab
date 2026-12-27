//! Admission, final byte checkpoints and integrity samples share the service clock.
use super::*;
use crate::billing::{
    Period,
    delivery::{METER_REVISION, STALE_CHECKPOINT_SECONDS},
};
use SqlValue::{Integer, Null, Text};

pub(super) fn month(seconds: i64) -> Result<Period> {
    time::OffsetDateTime::from_unix_timestamp(seconds)
        .ok()
        .and_then(|t| Period::at(t).ok())
        .ok_or(Error::Invalid("invalid metering timestamp"))
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Source {
    pub organization: Uuid,
    pub repository: Uuid,
    pub repository_name: Option<String>,
    pub ownership_epoch: i64,
    pub placement_generation: Option<i64>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Attempt {
    #[serde(flatten)]
    pub source: Source,
    pub attempt: Uuid,
    pub surface: Option<String>,
    pub meter_revision: Option<i32>,
    pub period_start: i64,
    pub admitted_at: i64,
    pub export: bool,
    pub confirmed_bytes: i64,
    pub checkpoint_us: i64,
    pub terminal: bool,
    pub incomplete: bool,
    pub waiver_digest: Option<String>,
    pub waived_us: Option<i64>,
}

fn insert(ctx: &Transaction<'_>, a: Attempt) -> Result<bool> {
    let source = a.source;
    let result=ctx.query("INSERT INTO billing_deliveries(attempt,organization,repository,repository_name,ownership_epoch,
        placement_generation,meter_revision,surface,period_start,admitted_at,export,confirmed_bytes,checkpoint_us,
        terminal,incomplete,waiver_digest,waived_us) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
        ON CONFLICT(attempt) DO NOTHING",
        &[Text(a.attempt.to_string()),key(source.organization)?,Text(source.repository.to_string()),
        source.repository_name.map_or(Null,Text),Integer(source.ownership_epoch),source.placement_generation.map_or(Null,Integer),
        a.meter_revision.map_or(Null,|v|Integer(v.into())),a.surface.map_or(Null,Text),Integer(a.period_start),
        Integer(a.admitted_at),Integer(a.export.into()),Integer(a.confirmed_bytes),Integer(a.checkpoint_us),
        Integer(a.terminal.into()),Integer(a.incomplete.into()),a.waiver_digest.map_or(Null,Text),a.waived_us.map_or(Null,Integer)])?;
    Ok(result.rows_affected == 1)
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Admission {
    Unmanaged,
    Expired,
    Open {
        end: i64,
        remaining_ms: i64,
        expires: bool,
    },
}

pub(crate) struct Admit;

impl Mutation for Admit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 35;
    type Input = (Source, Uuid, String);
    type Output = Admission;

    fn execute(
        ctx: &mut Transaction<'_>,
        (source, attempt, surface): Self::Input,
    ) -> Result<MutationResult<Admission>> {
        let now = ctx.now_ms();
        let at = now / 1000;
        let rows = ctx.query(
            "SELECT cancellation,expires FROM billing_checkout WHERE organization=?",
            &[key(source.organization)?],
        )?;
        let Some(row) = rows.rows.first() else {
            return Ok(MutationResult::Success(Admission::Unmanaged));
        };
        let [cancel, expires] = row.as_slice() else {
            return Err(Error::SchemaUnavailable);
        };
        if matches!(expires,Integer(end) if *end<=at) {
            return Ok(MutationResult::Success(Admission::Expired));
        }
        let export = matches!(cancel,Integer(end) if *end<=at);
        let period = month(at)?;
        let end = match if export { expires } else { cancel } {
            Integer(limit) => period.end.min(*limit),
            Null => period.end,
            _ => return Err(Error::SchemaUnavailable),
        };
        let expires = export && expires == &Integer(end);
        if !insert(
            ctx,
            Attempt {
                source,
                attempt,
                surface: Some(surface),
                meter_revision: Some(METER_REVISION),
                period_start: period.start,
                admitted_at: at,
                export,
                confirmed_bytes: 0,
                checkpoint_us: now * 1000,
                terminal: false,
                incomplete: false,
                waiver_digest: None,
                waived_us: None,
            },
        )? {
            return Err(Error::Invalid("duplicate delivery attempt"));
        }
        Ok(MutationResult::Success(Admission::Open {
            end,
            remaining_ms: end * 1000 - now,
            expires,
        }))
    }
}

pub(crate) struct Checkpoint;

impl Mutation for Checkpoint {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 36;
    type Input = (Uuid, i64, bool);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (attempt, bytes, terminal): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let saved=ctx.query("UPDATE billing_deliveries SET confirmed_bytes=max(confirmed_bytes,?2),terminal=terminal OR ?3,
            checkpoint_us=CASE WHEN terminal THEN checkpoint_us ELSE ?4 END WHERE attempt=?1 AND incomplete=0
            AND waiver_digest IS NULL AND (terminal=0 OR confirmed_bytes=?2) AND (NOT ?3 OR ?2>=confirmed_bytes)",
            &[Text(attempt.to_string()),Integer(bytes),Integer(terminal.into()),Integer(ctx.now_ms()*1000)])?;
        Ok(MutationResult::Success(saved.rows_affected == 1))
    }
}

pub(crate) struct Fence;

impl Mutation for Fence {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 37;
    type Input = ();
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<MutationResult<()>> {
        ctx.query("UPDATE billing_deliveries SET incomplete=1 WHERE attempt IN (
            SELECT attempt FROM billing_deliveries WHERE terminal=0 AND incomplete=0 AND checkpoint_us<?
            ORDER BY checkpoint_us,attempt LIMIT 400)",&[Integer(ctx.now_ms()*1000-STALE_CHECKPOINT_SECONDS*1_000_000)])?;
        Ok(MutationResult::Success(()))
    }
}

pub(crate) struct Waive;

impl Mutation for Waive {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 38;
    type Input = (Uuid, i64, Uuid, i64, String);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (payer, start, attempt, bytes, digest): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let saved=ctx.query("UPDATE billing_deliveries SET terminal=1,incomplete=0,waiver_digest=?5,waived_us=coalesce(waived_us,?6)
            WHERE organization=?1 AND period_start=?2 AND attempt=?3 AND confirmed_bytes=?4 AND export=0
            AND meter_revision=?7 AND (incomplete=1 OR waiver_digest=?5)",
            &[key(payer)?,Integer(start),Text(attempt.to_string()),Integer(bytes),Text(digest),Integer(ctx.now_ms()*1000),Integer(METER_REVISION.into())])?;
        Ok(MutationResult::Success(saved.rows_affected == 1))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Sample {
    #[serde(flatten)]
    pub source: Source,
    pub state_digest: String,
    pub observed_at: i64,
    pub git_bytes: i64,
    pub xet_bytes: i64,
    pub lfs_bytes: i64,
}

fn sample(ctx: &Transaction<'_>, v: Sample) -> Result<()> {
    let s = v.source;
    ctx.query("INSERT INTO billing_samples(organization,period_start,repository,ownership_epoch,placement_generation,
      repository_name,state_digest,observed_at,git_bytes,xet_bytes,lfs_bytes)
      SELECT organization,?,?,?,?,?,?,?,?,?,? FROM billing_checkout WHERE organization=?
      ON CONFLICT(organization,period_start,repository,ownership_epoch,placement_generation) DO UPDATE SET
      state_digest=excluded.state_digest,observed_at=excluded.observed_at,repository_name=excluded.repository_name,
      git_bytes=excluded.git_bytes,xet_bytes=excluded.xet_bytes,lfs_bytes=excluded.lfs_bytes
      WHERE observed_at<excluded.observed_at",
      &[Integer(month(v.observed_at)?.start),Text(s.repository.to_string()),Integer(s.ownership_epoch),
        s.placement_generation.map_or(Null,Integer),s.repository_name.map_or(Null,Text),Text(v.state_digest),
        Integer(v.observed_at),Integer(v.git_bytes),Integer(v.xet_bytes),Integer(v.lfs_bytes),key(s.organization)?])?;
    Ok(())
}

pub(crate) struct Observe;

impl Mutation for Observe {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 39;
    type Input = Sample;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, v: Sample) -> Result<MutationResult<()>> {
        sample(ctx, v)?;
        Ok(MutationResult::Success(()))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Page {
    Attempts(Vec<Attempt>),
    Retained(Vec<(Uuid, retention::Interval)>),
    Sources(Vec<(String, sources::Certificate, bool, bool)>),
    Samples(Vec<Sample>),
    Payments(Vec<(payments::Payment, i64)>),
    Hold(bool),
    Seals(Vec<(Uuid, String, String, crate::billing::UsageRow, i64)>),
    Notes(Vec<settlement::Credit>),
    Adjustments(Vec<settlement::Adjustment>),
    Reviews(Vec<delivery_review::Window>),
    Frozen(Vec<(Uuid, i64)>),
    Protections(Vec<(Uuid, i64, String, i64, i64)>),
    StorageReviews(Vec<review::Review>),
    TransferClocks(Vec<(Uuid, i64)>),
    #[cfg(test)]
    FixtureStorage(review::Review),
    Claims(Vec<physical::Claim>),
    Limits(Vec<(Uuid, Option<i64>, i64)>),
    Transfers(Vec<(Uuid, Uuid, i64, Uuid, Uuid, i64, String)>),
    Cursors(Vec<(Uuid, String)>),
    Lifecycle(Vec<lifecycle::Legacy>),
    Finish,
    #[cfg(test)]
    Fixture(Vec<Attempt>),
    #[cfg(test)]
    FixtureSources(Vec<(String, sources::Certificate, bool, bool)>),
}

pub(crate) struct Import;

impl Mutation for Import {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 40;
    type Input = Page;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, page: Page) -> Result<MutationResult<()>> {
        #[cfg(test)]
        let fixture = matches!(
            &page,
            Page::Fixture(_) | Page::FixtureSources(_) | Page::FixtureStorage(_)
        );
        #[cfg(not(test))]
        let fixture = false;
        if !fixture
            && ctx
                .query("SELECT 1 FROM billing_import WHERE meter_ready=0", &[])?
                .rows
                .is_empty()
        {
            return Ok(MutationResult::Success(()));
        }
        match page {
            Page::Sources(rows) => {
                for (source, certificate, quarantined, projected) in rows {
                    sources::record(ctx, &source, certificate, quarantined, projected)?;
                }
            }
            Page::Retained(rows) => {
                for (payer, row) in rows {
                    retention::insert(ctx, payer, None, row)?;
                }
            }
            Page::Hold(paused) => {
                collection::SetHold::execute(ctx, paused)?;
            }
            Page::Seals(rows) => {
                for (payer, customer, evidence, usage, after) in rows {
                    let start = usage.period_start;
                    if !matches!(
                        payments::Seal::execute(ctx, (payer, customer, evidence, usage))?,
                        MutationResult::Success(Some(_))
                    ) {
                        return Err(Error::Invalid("conflicting imported seal"));
                    }
                    ctx.query("UPDATE billing_seals SET collect_ms=? WHERE organization=? AND period=? AND collect_ms IS NOT NULL
                        AND NOT EXISTS(SELECT 1 FROM billing_invoices WHERE organization=?2 AND period=?3)",
                        &[Integer(after),key(payer)?,Integer(start)])?;
                }
            }
            Page::Payments(rows) => {
                for (payment, refresh) in rows {
                    let args = [
                        key(payment.payer)?,
                        Integer(payment.period),
                        Integer(refresh),
                    ];
                    // A restored SQL snapshot must not reopen a settled Cell invoice.
                    let id = payment.invoice.clone().map_or(Null, Text);
                    let total = payment.total;
                    let _ = payments::Reconcile::execute(ctx, payment)?;
                    let saved=ctx.query("UPDATE billing_invoices SET refresh_ms=?3 WHERE organization=?1 AND period=?2 AND invoice IS ?4 AND total=?5",
                        &[args[0].clone(),args[1].clone(),args[2].clone(),id,Integer(total)])?;
                    if saved.rows_affected != 1 {
                        return Err(Error::Invalid("conflicting imported invoice"));
                    }
                }
            }
            Page::Notes(rows) => {
                for credit in rows {
                    settlement::Note::execute(ctx, credit)?;
                }
            }
            Page::Adjustments(rows) => {
                for adj in rows {
                    let version = settlement::Revision::execute(ctx, adj.id.clone())?;
                    if !matches!(
                        settlement::Apply::execute(ctx, (version, adj))?,
                        MutationResult::Success(true)
                    ) {
                        return Err(Error::Invalid("conflicting imported adjustment"));
                    }
                }
            }
            Page::Samples(rows) => {
                for row in rows {
                    sample(ctx, row)?;
                }
            }
            Page::Attempts(rows) => {
                for row in rows {
                    insert(ctx, row)?;
                }
            }
            Page::Reviews(rows) => {
                for row in rows {
                    if !delivery_review::store(ctx, row)? {
                        return Err(Error::Invalid("conflicting delivery approval"));
                    }
                }
            }
            Page::Frozen(rows) => {
                for (payer, end) in rows {
                    ctx.query(
                        "UPDATE billing_checkout SET frozen_through=? WHERE organization=?",
                        &[Integer(end), key(payer)?],
                    )?;
                }
            }
            Page::Protections(rows) => {
                for (repo, generation, k, at, retry) in rows {
                    ctx.query("INSERT INTO billing_lfs_protection(repository,generation,object_key,protected_us,retry_ms)
                    VALUES(?,?,?,?,?) ON CONFLICT DO NOTHING",&[key(repo)?,Integer(generation),Text(k),Integer(at),Integer(retry)])?;
                }
            }
            Page::StorageReviews(rows) => {
                for r in rows {
                    review::insert(ctx, r)?;
                }
            }
            #[cfg(test)]
            Page::FixtureStorage(r) => review::insert(ctx, r)?,
            Page::TransferClocks(rows) => {
                for (event, ms) in rows {
                    if !review::bind_clock(ctx, event, ms)? {
                        return Err(Error::Invalid("inconsistent transfer clock"));
                    }
                }
            }
            Page::Claims(rows) => {
                for row in rows {
                    physical::import(ctx, row)?;
                }
            }
            Page::Limits(rows) => {
                for (payer, limit, total) in rows {
                    if ctx.query("UPDATE billing_checkout SET storage_max_bytes=? WHERE organization=? AND storage_reserved_bytes=?",
                    &[limit.map_or(Null,Integer),key(payer)?,Integer(total)])?.rows_affected!=1{
                    return Err(Error::Invalid("storage reservations disagree with account balance"))
                }
                }
            }
            Page::Transfers(rows) => {
                for (event, repo, generation, source, destination, epoch, state) in rows {
                    ctx.query("INSERT INTO billing_storage_transfers(event,repository,generation,source,destination,epoch,state)
                    VALUES(?,?,?,?,?,?,?) ON CONFLICT(event) DO NOTHING",
                    &[key(event)?,key(repo)?,Integer(generation),key(source)?,key(destination)?,Integer(epoch),Text(state)])?;
                }
            }
            Page::Cursors(rows) => {
                for (org, cursor) in rows {
                    ctx.query("INSERT INTO billing_catalog_cursors(organization,cursor) VALUES(?,?) ON CONFLICT DO NOTHING",&[key(org)?,Text(cursor)])?;
                }
            }
            Page::Lifecycle(rows) => {
                for (org, repo, epoch, action, event, revision, recorded_ms, observed) in rows {
                    lifecycle::record(
                        ctx,
                        org,
                        &lifecycle::Event {
                            action,
                            event,
                            revision,
                            recorded_ms,
                            affected: vec![(repo, epoch)],
                        },
                        observed,
                    )?;
                }
            }
            Page::Finish => {
                ctx.query(
                    "UPDATE billing_import SET meter_ready=1 WHERE singleton=1",
                    &[],
                )?;
            }
            #[cfg(test)]
            Page::FixtureSources(rows) => {
                for (source, certificate, quarantined, projected) in rows {
                    sources::record(ctx, &source, certificate, quarantined, projected)?;
                }
            }
            #[cfg(test)]
            Page::Fixture(rows) => {
                for row in rows {
                    insert(ctx, row)?;
                }
            }
        }
        Ok(MutationResult::Success(()))
    }
}
