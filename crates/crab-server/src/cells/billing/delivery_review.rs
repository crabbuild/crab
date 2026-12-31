//! A frozen window excludes new admissions while its immutable evidence is paged.
use super::*;
use crate::billing::delivery::METER_REVISION;
use SqlValue::{Blob, Integer, Text};

#[derive(Serialize, Deserialize)]
pub(crate) struct Window {
    pub organization: Uuid,
    pub period_start: i64,
    pub period_end: i64,
    pub active_start: i64,
    pub active_end: i64,
    pub meter_revision: i32,
    pub audit_digest: String,
    pub frozen: bool,
    pub certified: bool,
}

pub(super) fn store(ctx: &Transaction<'_>, v: Window) -> Result<bool> {
    let saved=ctx.query("INSERT INTO billing_delivery_windows(organization,period_start,period_end,active_start,active_end,
        meter_revision,audit_digest,frozen,certified) VALUES(?,?,?,?,?,?,?,?,?)
        ON CONFLICT(organization,period_start) DO UPDATE SET audit_digest=excluded.audit_digest
        WHERE (period_end,active_start,active_end,meter_revision,audit_digest)=
              (excluded.period_end,excluded.active_start,excluded.active_end,excluded.meter_revision,excluded.audit_digest)",
        &[key(v.organization)?,Integer(v.period_start),Integer(v.period_end),Integer(v.active_start),Integer(v.active_end),
        Integer(v.meter_revision.into()),Text(v.audit_digest),Integer(v.frozen.into()),Integer(v.certified.into())])?;
    Ok(saved.rows_affected == 1)
}

pub(crate) struct Approve;

impl Mutation for Approve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 41;
    type Input = (Uuid, i64, String);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (payer, start, audit_digest): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let period = meter::month(start)?;
        let Some(account) = service::Status::execute(ctx, payer)? else {
            return Ok(MutationResult::Success(false));
        };
        let Some(activated) = account.activated_at else {
            return Ok(MutationResult::Success(false));
        };
        let active_start = start.max(activated);
        let active_end = account
            .cancellation_at
            .unwrap_or(period.end)
            .min(period.end);
        if !account.payment_ready
            || period.start != start
            || period.end > account.observed_at
            || active_start >= active_end
        {
            return Ok(MutationResult::Success(false));
        }
        Ok(MutationResult::Success(store(
            ctx,
            Window {
                organization: payer,
                period_start: start,
                period_end: period.end,
                active_start,
                active_end,
                meter_revision: METER_REVISION,
                audit_digest,
                frozen: false,
                certified: false,
            },
        )?))
    }
}

pub(crate) struct Lookup;

impl Read for Lookup {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 17;
    type Input = (Uuid, i64);
    type Output = Option<Window>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (organization, period_start): Self::Input,
    ) -> Result<Self::Output> {
        let rows = ctx.query(
            "SELECT period_end,active_start,active_end,meter_revision,audit_digest,frozen,certified
             FROM billing_delivery_windows WHERE organization=? AND period_start=?",
            &[key(organization)?, Integer(period_start)],
        )?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some(
                [
                    Integer(end),
                    Integer(a),
                    Integer(b),
                    Integer(rev),
                    Text(digest),
                    Integer(f),
                    Integer(c),
                ],
            ) => Ok(Some(Window {
                organization,
                period_start,
                period_end: *end,
                active_start: *a,
                active_end: *b,
                meter_revision: i32::try_from(*rev).map_err(|_| Error::SchemaUnavailable)?,
                audit_digest: digest.clone(),
                frozen: *f != 0,
                certified: *c != 0,
            })),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Ready;

impl Read for Ready {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 18;
    type Input = ();
    type Output = Option<(Uuid, i64)>;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        // Skip blocked payers. Any pre-service bytes crossing the boundary
        // prevent certification even when their attempt belongs to an older month.
        let rows=ctx.query("SELECT r.organization,r.period_start FROM billing_delivery_windows r
            JOIN billing_checkout a USING(organization)
            WHERE r.certified=0 AND r.meter_revision=?1 AND a.ready=1 AND a.activated IS NOT NULL
            AND r.active_start=max(a.activated,r.period_start)
            AND r.active_end=min(coalesce(a.cancellation,r.period_end),r.period_end) AND r.period_end<=?2
            AND (r.frozen=1 OR (
              NOT EXISTS(SELECT 1 FROM billing_deliveries d WHERE d.organization=r.organization AND d.export=0
                   AND d.period_start=r.period_start AND (d.terminal=0 OR d.meter_revision IS NOT ?1 OR d.admitted_at>=r.active_end))
              AND NOT EXISTS(SELECT 1 FROM billing_deliveries d WHERE d.organization=r.organization AND d.export=0
                   AND d.terminal=0 AND d.admitted_at<r.active_start)
              AND NOT EXISTS(SELECT 1 FROM billing_deliveries d WHERE d.organization=r.organization AND d.export=0
                   AND d.confirmed_bytes>0 AND d.checkpoint_us>r.active_start*1000000 AND d.admitted_at<r.active_start)))
            ORDER BY r.period_start,r.organization LIMIT 1",&[Integer(METER_REVISION.into()),Integer(ctx.now_ms()/1000)])?;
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

pub(crate) struct Freeze;

impl Mutation for Freeze {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 42;
    type Input = (Uuid, i64);
    type Output = Option<Window>;

    fn execute(ctx: &mut Transaction<'_>, id: Self::Input) -> Result<MutationResult<Self::Output>> {
        // Repeat eligibility inside the same Cell turn as the admission fence.
        if Ready::execute(ctx, ())? != Some(id) {
            return Ok(MutationResult::Success(None));
        }
        let mut window = Lookup::execute(ctx, id)?.ok_or(Error::SchemaUnavailable)?;
        if !window.frozen {
            let payer = key(id.0)?;
            ctx.query("UPDATE billing_checkout SET frozen_through=max(coalesce(frozen_through,?1),?1) WHERE organization=?2",
                &[Integer(window.period_end),payer.clone()])?;
            ctx.query("UPDATE billing_delivery_windows SET frozen=1 WHERE organization=? AND period_start=?",&[payer,Integer(id.1)])?;
            window.frozen = true;
        }
        Ok(MutationResult::Success(Some(window)))
    }
}

pub(crate) struct Published;

impl Mutation for Published {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 43;
    type Input = sources::Certificate;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, c: Self::Input) -> Result<MutationResult<()>> {
        let saved=ctx.query("UPDATE billing_delivery_windows SET certified=1
            WHERE organization=? AND period_start=? AND period_end=? AND active_start=? AND active_end=? AND frozen=1",
            &[key(c.organization)?,Integer(c.period_start),Integer(c.measured_through),Integer(c.active_start),Integer(c.active_end)])?;
        if saved.rows_affected != 1 {
            return Err(Error::Invalid("missing frozen delivery window"));
        }
        sources::record(ctx, "delivery", c, false, false)?;
        Ok(MutationResult::Success(()))
    }
}
