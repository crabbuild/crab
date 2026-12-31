//! Certified sources, independent of the settlement projection.
use super::*;
use SqlValue::{Blob, Integer, Text};

#[derive(Serialize, Deserialize)]
pub(crate) struct Certificate {
    pub organization: Uuid,
    pub period_start: i64,
    pub measured_through: i64,
    pub active_start: i64,
    pub active_end: i64,
    pub quantity: String,
    pub evidence_digest: String,
}

pub(super) fn record(
    ctx: &Transaction<'_>,
    source: &str,
    c: Certificate,
    quarantined: bool,
    projected: bool,
) -> Result<()> {
    let month = meter::month(c.period_start)?;
    let quantity = c
        .quantity
        .parse::<i128>()
        .map_err(|_| Error::Invalid("invalid certified quantity"))?;
    let max = if source == "delivery" {
        i128::from(i64::MAX)
    } else {
        i128::from(i64::MAX) * 2678400
    };
    if !(0..=max).contains(&quantity)
        || month.start != c.period_start
        || month.end != c.measured_through
    {
        return Err(Error::Invalid("invalid monthly certificate"));
    }
    let saved=ctx.query("INSERT INTO billing_sources(organization,period_start,source,measured_through,active_start,active_end,
        quantity,evidence_digest,quarantined,projected) VALUES(?,?,?,?,?,?,?,?,?,?)
        ON CONFLICT(organization,period_start,source) DO UPDATE SET evidence_digest=excluded.evidence_digest
        WHERE (measured_through,active_start,active_end,quantity,evidence_digest)=
        (excluded.measured_through,excluded.active_start,excluded.active_end,excluded.quantity,excluded.evidence_digest)",
        &[key(c.organization)?,Integer(c.period_start),Text(source.into()),Integer(c.measured_through),
        Integer(c.active_start),Integer(c.active_end),Text(c.quantity),Text(c.evidence_digest),
        Integer(quarantined.into()),Integer(projected.into())])?;
    if saved.rows_affected != 1 {
        return Err(Error::Invalid("conflicting monthly certificate"));
    }
    Ok(())
}

pub(crate) struct Lookup;

impl Read for Lookup {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 24;
    type Input = (Uuid, i64, String);
    type Output = Option<(String, String, bool)>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (payer, period, kind): Self::Input,
    ) -> Result<Self::Output> {
        let rows=ctx.query("SELECT quantity,evidence_digest,quarantined FROM billing_sources WHERE organization=? AND period_start=? AND source=?",
            &[key(payer)?,Integer(period),Text(kind)])?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Text(amount), Text(digest), Integer(q)]) => {
                Ok(Some((amount.clone(), digest.clone(), *q != 0)))
            }
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Pair {
    pub retention: Certificate,
    pub delivery_proof: String,
    pub downloads: i64,
    pub customer: String,
}

pub(crate) struct Ready;

impl Read for Ready {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 25;
    type Input = ();
    type Output = Option<Pair>;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        let rows=ctx.query("SELECT r.organization,r.period_start,r.measured_through,r.active_start,r.active_end,r.quantity,
            r.evidence_digest,e.quantity,e.evidence_digest,a.customer
            FROM billing_sources r JOIN billing_sources e USING(organization,period_start,measured_through,active_start,active_end)
            JOIN billing_checkout a USING(organization)
            JOIN billing_delivery_windows w USING(organization,period_start,active_start,active_end)
            WHERE r.source='retention' AND e.source='delivery' AND r.projected=0 AND r.quarantined=0 AND e.quarantined=0
              AND w.frozen=1 AND w.certified=1 AND w.period_end=r.measured_through
              AND r.measured_through<=? AND a.activated IS NOT NULL AND a.ready=1 AND a.customer IS NOT NULL
              AND r.active_start=max(a.activated,r.period_start)
              AND r.active_end=min(r.measured_through,coalesce(a.cancellation,r.measured_through))
            ORDER BY r.period_start,r.organization LIMIT 1",&[Integer(ctx.now_ms()/1000)])?;
        let Some(row) = rows.rows.first() else {
            return Ok(None);
        };
        let [
            Blob(payer),
            Integer(start),
            Integer(end),
            Integer(from),
            Integer(to),
            Text(storage),
            Text(proof),
            Text(bytes),
            Text(delivery),
            Text(customer),
        ] = row.as_slice()
        else {
            return Err(Error::SchemaUnavailable);
        };
        let retention = Certificate {
            organization: Uuid::from_slice(payer).map_err(|_| Error::SchemaUnavailable)?,
            period_start: *start,
            measured_through: *end,
            active_start: *from,
            active_end: *to,
            quantity: storage.clone(),
            evidence_digest: proof.clone(),
        };
        Ok(Some(Pair {
            retention,
            delivery_proof: delivery.clone(),
            downloads: bytes.parse().map_err(|_| Error::SchemaUnavailable)?,
            customer: customer.clone(),
        }))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum State {
    Quarantine,
    Projected,
}

pub(crate) struct Finish;

impl Mutation for Finish {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 45;
    type Input = (Uuid, i64, State);
    type Output = ();

    fn execute(
        ctx: &mut Transaction<'_>,
        (payer, start, state): Self::Input,
    ) -> Result<MutationResult<()>> {
        let sql = match state {
            State::Quarantine => {
                "UPDATE billing_sources SET quarantined=1 WHERE organization=? AND period_start=? AND projected=0"
            }
            State::Projected => {
                "UPDATE billing_sources SET projected=1 WHERE organization=? AND period_start=? AND quarantined=0"
            }
        };
        ctx.query(sql, &[key(payer)?, Integer(start)])?;
        Ok(MutationResult::Success(()))
    }
}

pub(crate) struct Ages;

impl Read for Ages {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 26;
    type Input = ();
    type Output = (i64, i64, i64);

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        let now = ctx.now_ms() / 1000;
        let rows = ctx.query(include_str!("ages.sql"), &[Integer(now)])?;
        match rows.rows.first().map(Vec::as_slice) {
            Some([Integer(d), Integer(r)]) => Ok((now, *d, *r)),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}
