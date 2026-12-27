//! Independent invoice claims and a merchant-wide drain for hold changes.
use super::*;
use crate::billing::UsageRow;
use SqlValue::{Blob, Integer, Text};

pub(crate) const LEASE_MS: i64 = 90_000;
pub(crate) type PeriodKey = (Uuid, i64);

pub(crate) struct Hold;

impl Read for Hold {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 33;
    type Input = ();
    type Output = (bool, bool);

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        let rows=ctx.query("SELECT paused,NOT EXISTS(SELECT 1 FROM billing_collectors c WHERE c.paused<>b.paused AND expires>?)
            FROM billing_import b WHERE singleton=1",&[Integer(ctx.now_ms())])?;
        match rows.rows.first().map(Vec::as_slice) {
            Some([Integer(p), Integer(drained)]) => Ok((*p == 1, *drained == 1)),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct SetHold;

impl Mutation for SetHold {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 49;
    type Input = bool;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, paused: bool) -> Result<MutationResult<()>> {
        ctx.query(
            "UPDATE billing_import SET paused=? WHERE singleton=1",
            &[Integer(paused.into())],
        )?;
        Ok(MutationResult::Success(()))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Sealed {
    pub evidence: String,
    pub customer: String,
    pub invoice: Option<String>,
    pub usage: UsageRow,
}

pub(crate) struct Lookup;

impl Read for Lookup {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 34;
    type Input = PeriodKey;
    type Output = Option<Sealed>;

    fn execute(ctx: &mut Transaction<'_>, (payer, start): Self::Input) -> Result<Self::Output> {
        let rows=ctx.query("SELECT s.evidence,s.customer,i.invoice,s.usage FROM billing_seals s
            LEFT JOIN billing_invoices i USING(organization,period) WHERE s.organization=? AND s.period=?",
            &[key(payer)?,Integer(start)])?;
        match rows.rows.first().map(Vec::as_slice) {
            Some([Text(d), Text(c), invoice, Text(v)]) => Ok(Some(Sealed {
                evidence: d.clone(),
                customer: c.clone(),
                invoice: usage::text(invoice)?,
                usage: serde_json::from_str(v)?,
            })),
            None => Ok(None),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Due;

impl Read for Due {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 35;
    type Input = ();
    type Output = Option<PeriodKey>;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        if Hold::execute(ctx, ())? != (false, true) {
            return Ok(None);
        }
        let rows=ctx.query("SELECT s.organization,s.period FROM billing_seals s JOIN billing_checkout a USING(organization)
             WHERE s.collect_ms<=?1 AND a.ready=1 AND a.activated IS NOT NULL AND a.customer=s.customer
               AND a.activated<=json_extract(s.usage,'$.active_start')
               AND (a.cancellation IS NULL OR a.cancellation>=json_extract(s.usage,'$.active_end'))
               AND json_extract(s.usage,'$.period_end')<=?1/1000
               AND NOT EXISTS(SELECT 1 FROM billing_deliveries d WHERE d.organization=s.organization
                    AND d.period_start=s.period AND d.terminal=0 AND d.export=0)
               AND NOT EXISTS(SELECT 1 FROM billing_collectors c WHERE c.resource=hex(s.organization)||':'||s.period AND expires>?1)
             ORDER BY s.collect_ms,s.period,s.organization LIMIT 1",&[Integer(ctx.now_ms())])?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Blob(org), Integer(start)]) => Ok(Some((
                Uuid::from_slice(org).map_err(|_| Error::SchemaUnavailable)?,
                *start,
            ))),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy)]
pub(crate) enum Job {
    Collect(PeriodKey),
    Recover(PeriodKey),
    Stage,
}

pub(crate) struct Claim;

impl Mutation for Claim {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 50;
    type Input = (Job, Uuid);
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, (job, id): Self::Input) -> Result<MutationResult<bool>> {
        let paused = !matches!(job, Job::Collect(_));
        if Hold::execute(ctx, ())? != (paused, true) {
            return Ok(MutationResult::Success(false));
        }
        if let Job::Collect(k) = job
            && Due::execute(ctx, ())? != Some(k)
        {
            return Ok(MutationResult::Success(false));
        }
        let name = match job {
            Job::Stage => "stage".to_owned(),
            Job::Collect((payer, start)) | Job::Recover((payer, start)) => format!(
                "{}:{start}",
                payer.simple().to_string().to_ascii_uppercase()
            ),
        };
        let now = ctx.now_ms();
        ctx.query(
            "DELETE FROM billing_collectors WHERE expires<=?",
            &[Integer(now)],
        )?;
        let saved=ctx.query("INSERT INTO billing_collectors(resource,owner,paused,expires) VALUES(?,?,?,?) ON CONFLICT DO NOTHING",
            &[Text(name),key(id)?,Integer(paused.into()),Integer(now+LEASE_MS)])?;
        Ok(MutationResult::Success(saved.rows_affected == 1))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Action {
    Renew,
    Release,
    Retry(PeriodKey),
    Recovered(PeriodKey),
}

pub(crate) struct Update;

impl Mutation for Update {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 51;
    type Input = (Uuid, Action);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (id, action): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let now = ctx.now_ms();
        if matches!(action, Action::Renew) {
            let renewed = ctx.query(
                "UPDATE billing_collectors SET expires=? WHERE owner=? AND expires>?",
                &[Integer(now + LEASE_MS), key(id)?, Integer(now)],
            )?;
            return Ok(MutationResult::Success(renewed.rows_affected == 1));
        }
        let released = ctx.query(
            "DELETE FROM billing_collectors WHERE owner=? AND expires>?",
            &[key(id)?, Integer(now)],
        )?;
        if released.rows_affected != 1 {
            return Ok(MutationResult::Success(false));
        }
        // A verified draft needs immediate revalidation on resume, even
        // when a lost reply left a retry delay. Issued periods stay closed.
        let ((payer, start), deadline) = match action {
            Action::Retry(period) => (period, now + 60_000),
            Action::Recovered(period) => (period, 0),
            Action::Release | Action::Renew => return Ok(MutationResult::Success(true)),
        };
        ctx.query("UPDATE billing_seals SET collect_ms=? WHERE organization=? AND period=? AND collect_ms IS NOT NULL",
            &[Integer(deadline),key(payer)?,Integer(start)])?;
        Ok(MutationResult::Success(true))
    }
}

#[cfg(test)]
pub(crate) struct Schedule;

#[cfg(test)]
impl Mutation for Schedule {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 52;
    type Input = (Uuid, i64, i64);
    type Output = ();

    fn execute(
        ctx: &mut Transaction<'_>,
        (payer, start, ms): Self::Input,
    ) -> Result<MutationResult<()>> {
        ctx.query("UPDATE billing_seals SET collect_ms=? WHERE organization=? AND period=? AND collect_ms IS NOT NULL",
            &[Integer(ms),key(payer)?,Integer(start)])?;
        Ok(MutationResult::Success(()))
    }
}

pub(crate) struct Latest;

impl Read for Latest {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 36;
    type Input = PeriodKey;
    type Output = Option<UsageRow>;

    fn execute(ctx: &mut Transaction<'_>, (payer, before): Self::Input) -> Result<Self::Output> {
        let rows=ctx.query("SELECT usage FROM billing_seals WHERE organization=? AND period<? ORDER BY period DESC LIMIT 1",
            &[key(payer)?,Integer(before)])?;
        match rows.rows.first().map(Vec::as_slice) {
            Some([Text(usage)]) => Ok(Some(serde_json::from_str(usage)?)),
            None => Ok(None),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Pending;

impl Read for Pending {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 37;
    type Input = PeriodKey;
    type Output = Option<(i64, i64, bool, bool, bool)>;

    fn execute(ctx: &mut Transaction<'_>, (payer, before): Self::Input) -> Result<Self::Output> {
        // Generate the service calendar before joining paid months. A later
        // payment must not conceal a month for which no seal exists.
        let rows=ctx.query("WITH RECURSIVE months(start,stop) AS (
            SELECT unixepoch(activated,'unixepoch','start of month'),min(coalesce(cancellation,?2),?2)
            FROM billing_checkout WHERE organization=?1 AND ready=1 AND activated<min(coalesce(cancellation,?2),?2)
            UNION ALL SELECT unixepoch(start,'unixepoch','+1 month'),stop FROM months
                WHERE unixepoch(start,'unixepoch','+1 month')<stop)
            SELECT start,unixepoch(start,'unixepoch','+1 month'),
                EXISTS(SELECT 1 FROM billing_seals WHERE organization=?1 AND period=m.start),
                EXISTS(SELECT 1 FROM billing_sources WHERE organization=?1 AND period_start=m.start AND quarantined=1),
                EXISTS(SELECT 1 FROM billing_operations WHERE organization=?1 AND period=m.start)
            FROM months m WHERE NOT EXISTS(SELECT 1 FROM billing_invoices WHERE organization=?1 AND period=m.start)
            ORDER BY start LIMIT 1",&[key(payer)?,Integer(before)])?;
        match rows.rows.first().map(Vec::as_slice) {
            Some(
                [
                    Integer(start),
                    Integer(end),
                    Integer(sealed),
                    Integer(held),
                    Integer(started),
                ],
            ) => Ok(Some((
                *start,
                *end,
                *sealed == 1,
                *held == 1,
                *started == 1,
            ))),
            None => Ok(None),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}
