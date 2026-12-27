//! Storage approval and certification share the retention writer fence.
use super::*;
use SqlValue::{Blob, Integer, Text};
use retention::Writer;

#[derive(Serialize, Deserialize)]
pub(crate) struct Review {
    pub organization: Uuid,
    pub period: i64,
    pub period_end: i64,
    pub active_start: i64,
    pub active_end: i64,
    pub audit: String,
    pub manifest: Value,
    pub approved_ms: i64,
    pub retry_ms: i64,
    pub certified: bool,
}

pub(super) fn insert(ctx: &Transaction<'_>, r: Review) -> Result<()> {
    ctx.query("INSERT INTO billing_storage_reviews
        (organization,period,period_end,active_start,active_end,audit,manifest,approved_ms,retry_ms,certified)
        VALUES(?,?,?,?,?,?,?,?,?,?) ON CONFLICT DO NOTHING",
        &[key(r.organization)?,Integer(r.period),Integer(r.period_end),Integer(r.active_start),Integer(r.active_end),
          Text(r.audit),Text(serde_json::to_string(&r.manifest)?),Integer(r.approved_ms),Integer(r.retry_ms),Integer(r.certified.into())])?;
    Ok(())
}

pub(crate) struct Lookup;

impl Read for Lookup {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 47;
    type Input = (Uuid, i64);
    type Output = Option<Review>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (organization, period): Self::Input,
    ) -> Result<Self::Output> {
        let rows=ctx.query("SELECT period_end,active_start,active_end,audit,manifest,approved_ms,retry_ms,certified
            FROM billing_storage_reviews WHERE organization=? AND period=?",&[key(organization)?,Integer(period)])?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some(
                [
                    Integer(end),
                    Integer(start),
                    Integer(stop),
                    Text(audit),
                    Text(body),
                    Integer(approved),
                    Integer(retry),
                    Integer(certified),
                ],
            ) => Ok(Some(Review {
                organization,
                period,
                period_end: *end,
                active_start: *start,
                active_end: *stop,
                audit: audit.clone(),
                manifest: serde_json::from_str(body)?,
                approved_ms: *approved,
                retry_ms: *retry,
                certified: *certified == 1,
            })),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

fn active(
    ctx: &mut Transaction<'_>,
    payer: Uuid,
    start: i64,
    end: i64,
) -> Result<Option<(i64, i64)>> {
    let Some(account) = service::Status::execute(ctx, payer)? else {
        return Ok(None);
    };
    let Some(at) = account.activated_at else {
        return Ok(None);
    };
    let from = start.max(at);
    let until = account.cancellation_at.map_or(end, |t| t.min(end));
    Ok(
        (account.payment_ready && account.observed_at >= end && from < until)
            .then_some((from, until)),
    )
}

pub(crate) struct Submit;

impl Mutation for Submit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 61;
    type Input = (Uuid, i64, String, Value, Option<i64>);
    type Output = Option<(i64, i64, bool)>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (org, start, audit, manifest, replace): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let period = meter::month(start)?;
        if start != period.start
            || audit.len() != 64
            || !audit.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
        {
            return Ok(MutationResult::Rejected(None));
        }
        let Some((from, until)) = active(ctx, org, start, period.end)? else {
            return Ok(MutationResult::Rejected(None));
        };
        let mut now = ctx.now_ms();
        if let Some(prior) = Lookup::execute(ctx, (org, start))? {
            if (from, until, period.end) != (prior.active_start, prior.active_end, prior.period_end)
            {
                return Ok(MutationResult::Rejected(None));
            }
            if prior.manifest == manifest && prior.audit == audit {
                return Ok(MutationResult::Success(Some((
                    from,
                    until,
                    prior.certified,
                ))));
            }
            // A replacement can only supersede the exact invalid review the
            // caller rechecked. Preserve monotonicity across same-ms retries.
            if prior.certified || replace != Some(prior.approved_ms) {
                return Ok(MutationResult::Rejected(None));
            }
            now = now.max(prior.approved_ms.saturating_add(1));
            ctx.query(
                "DELETE FROM billing_storage_reviews WHERE organization=? AND period=?",
                &[key(org)?, Integer(start)],
            )?;
        }
        insert(
            ctx,
            Review {
                organization: org,
                period: start,
                period_end: period.end,
                active_start: from,
                active_end: until,
                audit,
                manifest,
                approved_ms: now,
                retry_ms: ctx.now_ms(),
                certified: false,
            },
        )?;
        Ok(MutationResult::Success(Some((from, until, false))))
    }
}

pub(crate) struct Claim;

impl Mutation for Claim {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 62;
    type Input = Uuid;
    type Output = Option<Writer>;

    fn execute(ctx: &mut Transaction<'_>, id: Uuid) -> Result<MutationResult<Self::Output>> {
        let now = ctx.now_ms();
        // Reuse the storage worker for interrupted reservation uploads.
        // Each tick reclaims a bounded number of expired pages with no new poll.
        ctx.query("DELETE FROM billing_claim_pages WHERE (batch,part) IN
            (SELECT batch,part FROM billing_claim_pages WHERE expires_ms<=? ORDER BY expires_ms LIMIT 8)",&[Integer(now)])?;
        let rows=ctx.query("SELECT organization,period,period_end,active_start,active_end FROM billing_storage_reviews WHERE certified=0 AND retry_ms<=?
            ORDER BY retry_ms,period,organization LIMIT 1",&[Integer(now)])?;
        let Some(row) = rows.rows.first() else {
            return Ok(MutationResult::Success(None));
        };
        let [
            Blob(org),
            Integer(period),
            Integer(end),
            Integer(from),
            Integer(until),
        ] = row.as_slice()
        else {
            return Err(Error::SchemaUnavailable);
        };
        let payer = Uuid::from_slice(org).map_err(|_| Error::SchemaUnavailable)?;
        let w = Writer {
            payer,
            period: *period,
            id,
        };
        ctx.query("UPDATE billing_storage_reviews SET writer=?,retry_ms=? WHERE organization=? AND period=?",
            &[key(id)?,Integer(now+60_000),key(payer)?,Integer(*period)])?;
        if active(ctx, payer, *period, *end)? != Some((*from, *until)) {
            return Ok(MutationResult::Success(None));
        }
        // Take over the staged interval generation in the same transaction.
        // A delayed worker cannot replace a newer review or append to its rows.
        let args = [key(payer)?, Integer(*period), key(id)?];
        let started=ctx.query("INSERT INTO billing_retention_windows(organization,period_start,writer)
                VALUES(?,?,?) ON CONFLICT(organization,period_start) DO UPDATE SET writer=excluded.writer
                WHERE proof IS NULL",&args)?;
        if started.rows_affected != 1 {
            return Err(Error::Invalid("review conflicts with certified inventory"));
        }
        Ok(MutationResult::Success(Some(w)))
    }
}

pub(crate) struct Due;

impl Read for Due {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 48;
    type Input = ();
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<bool> {
        Ok(!ctx
            .query(
                "SELECT 1 FROM billing_storage_reviews WHERE certified=0 AND retry_ms<=?1
                 UNION ALL SELECT 1 FROM billing_claim_pages WHERE expires_ms<=?1 LIMIT 1",
                &[Integer(ctx.now_ms())],
            )?
            .rows
            .is_empty())
    }
}

// Publication binds both sides of a handoff in the same transaction as
// the source certificate. A rejected manifest cannot fix a shared clock.
pub(super) fn finish(
    ctx: &mut Transaction<'_>,
    w: Writer,
    c: &sources::Certificate,
    clocks: Vec<(Uuid, i64)>,
) -> Result<bool> {
    let Some(r) = Lookup::execute(ctx, (w.payer, w.period))? else {
        return Ok(false);
    };
    if active(ctx, w.payer, w.period, r.period_end)? != Some((r.active_start, r.active_end))
        || (c.active_start, c.active_end, c.measured_through)
            != (r.active_start, r.active_end, r.period_end)
    {
        return Ok(false);
    }
    let saved=ctx.query("UPDATE billing_storage_reviews SET certified=1,writer=NULL WHERE organization=? AND period=? AND writer=? AND certified=0",
        &[key(w.payer)?,Integer(w.period),key(w.id)?])?;
    if saved.rows_affected != 1 {
        return Ok(false);
    }
    for (event, at) in clocks {
        if !bind_clock(ctx, event, at)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn bind_clock(ctx: &Transaction<'_>, event: Uuid, at: i64) -> Result<bool> {
    let saved = ctx.query(
        "UPDATE billing_storage_transfers SET committed_ms=?1 WHERE event=?2 AND state='completed'
        AND (committed_ms IS NULL OR committed_ms=?1)
        AND 2=(SELECT count(*) FROM billing_lifecycle l
            WHERE l.event=?2 AND l.repository=billing_storage_transfers.repository
              AND l.action IN ('transferred_out','transferred_in')
              AND ((l.organization=source AND l.action='transferred_out')
                OR (l.organization=destination AND l.action='transferred_in'))
              AND ?1 BETWEEN l.recorded_ms AND l.observed_ms)",
        &[Integer(at), key(event)?],
    )?;
    Ok(saved.rows_affected == 1)
}
