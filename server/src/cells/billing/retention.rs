//! Physical retention intervals. A retry replaces only unpublished pages.
use super::*;
use SqlValue::{Blob, Integer, Null, Text};

#[derive(Serialize, Deserialize)]
pub(crate) struct Interval {
    pub repository: Uuid,
    pub ownership_epoch: i64,
    pub placement: Uuid,
    pub object_digest: String,
    pub retained_from: i64,
    pub retained_until: Option<i64>,
    pub encoded_bytes: i64,
    pub source_digest: String,
}

pub(super) fn insert(
    ctx: &Transaction<'_>,
    payer: Uuid,
    period: Option<i64>,
    i: Interval,
) -> Result<()> {
    if let Some(month) = period {
        let bounds = meter::month(month)?;
        if bounds.start != month
            || i.retained_from < month
            || i.retained_until.is_none_or(|end| end > bounds.end)
        {
            return Err(Error::Invalid("retention outside month"));
        }
    }
    let stored=ctx.query("INSERT INTO billing_retained(organization,period_start,placement,object_digest,repository,
        ownership_epoch,retained_from,retained_until,encoded_bytes,source_digest) VALUES(?,?,?,?,?,?,?,?,?,?)
        ON CONFLICT(organization,placement,object_digest,repository,ownership_epoch,retained_from)
        DO UPDATE SET retained_until=CASE WHEN retained_until IS NULL THEN excluded.retained_until
            WHEN excluded.retained_until IS NULL THEN retained_until ELSE max(retained_until,excluded.retained_until) END
        WHERE encoded_bytes=excluded.encoded_bytes AND source_digest=excluded.source_digest AND period_start IS excluded.period_start",
        &[key(payer)?,period.map_or(Null,Integer),Text(i.placement.to_string()),Text(i.object_digest),
        Text(i.repository.to_string()),Integer(i.ownership_epoch),Integer(i.retained_from),
        i.retained_until.map_or(Null,Integer),Integer(i.encoded_bytes),Text(i.source_digest)])?;
    if stored.rows_affected != 1 {
        return Err(Error::Invalid("conflicting retained object"));
    }
    Ok(())
}

#[derive(Serialize, Deserialize, Clone, Copy)]
pub(crate) struct Writer {
    pub payer: Uuid,
    pub period: i64,
    pub id: Uuid,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Change {
    Clear,
    Append(Vec<Interval>),
    Certify(sources::Certificate, Vec<(Uuid, i64)>, String),
}

pub(crate) struct Project;

impl Mutation for Project {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 44;
    type Input = (Writer, Change);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (w, change): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let args = [key(w.payer)?, Integer(w.period), key(w.id)?];
        let rows=ctx.query("SELECT writer,proof FROM billing_retention_windows WHERE organization=? AND period_start=?",&args[..2])?;
        let Some([Blob(owner), proof]) = rows.rows.first().map(Vec::as_slice) else {
            return Err(Error::SchemaUnavailable);
        };
        if let Text(saved) = proof {
            let Change::Certify(c, ..) = &change else {
                // Clear reserves false for more pages. A stale worker must stop.
                return Err(Error::Invalid("retention window already certified"));
            };
            return Ok(MutationResult::Success(
                saved == &c.evidence_digest
                    && c.organization == w.payer
                    && c.period_start == w.period,
            ));
        }
        if owner != w.id.as_bytes() {
            return Err(Error::Invalid("superseded retention writer"));
        }
        match change {
            Change::Clear => {
                let removed = ctx.query(
                    "DELETE FROM billing_retained WHERE id IN (SELECT id FROM billing_retained
                    WHERE organization=? AND period_start=? LIMIT 256)",
                    &args[..2],
                )?;
                return Ok(MutationResult::Success(removed.rows_affected < 256));
            }
            Change::Append(rows) => {
                for row in rows {
                    insert(ctx, w.payer, Some(w.period), row)?;
                }
            }
            Change::Certify(c, clocks, cursor) => {
                // Reject an intervening audit page, including one that retires a
                // placement already counted by a previous projection page.
                if lifecycle::Head::execute(ctx, w.payer)? != cursor {
                    return Ok(MutationResult::Rejected(false));
                }
                if !review::finish(ctx, w, &c, clocks)? {
                    return Ok(MutationResult::Rejected(false));
                }
                publish(ctx, w, c)?;
            }
        }
        Ok(MutationResult::Success(true))
    }
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub(crate) struct Cursor {
    pub placement: String,
    pub object: String,
    pub start: i64,
    id: i64,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Span {
    pub cursor: Cursor,
    pub end: i64,
    pub bytes: i64,
    pub source: String,
}

pub(crate) struct Intervals;

impl Read for Intervals {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 23;
    type Input = (Uuid, i64, i64, Option<Uuid>, Cursor);
    type Output = Vec<Span>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (payer, start, end, writer, c): Self::Input,
    ) -> Result<Vec<Span>> {
        let month = meter::month(start)?;
        if end > month.end || end <= start {
            return Err(Error::Invalid("invalid retention period"));
        }
        let rows=ctx.query("SELECT placement,object_digest,retained_from,id,min(coalesce(retained_until,?4),?4),encoded_bytes,source_digest
            FROM billing_retained WHERE organization=?1 AND period_start=?2 AND retained_from<?4 AND retained_until>?3
            AND (placement,object_digest,retained_from,id)>(?5,?6,?7,?8)
            AND EXISTS(SELECT 1 FROM billing_retention_windows WHERE organization=?1 AND period_start=?2 AND (proof IS NOT NULL OR writer=?10))
            UNION ALL
            SELECT placement,object_digest,retained_from,id,min(coalesce(retained_until,?4),?4),encoded_bytes,source_digest
            FROM billing_retained WHERE organization=?1 AND period_start IS NULL AND retained_from<?4
            AND (retained_until IS NULL OR retained_until>?3) AND (placement,object_digest,retained_from,id)>(?5,?6,?7,?8)
            ORDER BY 1,2,3,4 LIMIT ?9",
            &[key(payer)?,Integer(month.start),Integer(start),Integer(end),Text(c.placement),Text(c.object),Integer(c.start),Integer(c.id),Integer(webhooks::PAGE as i64),writer.map(key).transpose()?.unwrap_or(Null)])?;
        rows.rows
            .iter()
            .map(|row| {
                let [
                    Text(p),
                    Text(o),
                    Integer(from),
                    Integer(id),
                    Integer(to),
                    Integer(bytes),
                    Text(source),
                ] = row.as_slice()
                else {
                    return Err(Error::SchemaUnavailable);
                };
                Ok(Span {
                    cursor: Cursor {
                        placement: p.clone(),
                        object: o.clone(),
                        start: *from,
                        id: *id,
                    },
                    end: *to,
                    bytes: *bytes,
                    source: source.clone(),
                })
            })
            .collect()
    }
}

fn publish(ctx: &Transaction<'_>, w: Writer, c: sources::Certificate) -> Result<()> {
    if c.organization != w.payer || c.period_start != w.period {
        return Err(Error::Invalid("wrong retention window"));
    }
    let digest = c.evidence_digest.clone();
    sources::record(ctx, "retention", c, false, false)?;
    ctx.query(
        "UPDATE billing_retention_windows SET proof=?3 WHERE organization=?1 AND period_start=?2",
        &[key(w.payer)?, Integer(w.period), Text(digest)],
    )?;
    Ok(())
}
