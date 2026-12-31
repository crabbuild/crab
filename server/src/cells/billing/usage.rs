//! Bounded delivery evidence pages and payer-scoped usage summaries.
use super::*;
use crate::billing::delivery::METER_REVISION;
use SqlValue::{Integer, Null, Text};
use meter::{Attempt, Source};

pub(super) fn text(v: &SqlValue) -> Result<Option<String>> {
    match v {
        Text(s) => Ok(Some(s.clone())),
        Null => Ok(None),
        _ => Err(Error::SchemaUnavailable),
    }
}

pub(super) fn number(v: &SqlValue) -> Result<Option<i64>> {
    match v {
        Integer(n) => Ok(Some(*n)),
        Null => Ok(None),
        _ => Err(Error::SchemaUnavailable),
    }
}

fn uuid(v: &str) -> Result<Uuid> {
    Uuid::parse_str(v).map_err(|_| Error::SchemaUnavailable)
}

pub(crate) struct Attempts;

impl Read for Attempts {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 19;
    type Input = (Uuid, i64, Option<Uuid>);
    type Output = Vec<Attempt>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (organization, period_start, after): Self::Input,
    ) -> Result<Self::Output> {
        let rows=ctx.query("SELECT attempt,repository,repository_name,ownership_epoch,placement_generation,surface,meter_revision,
            admitted_at,export,confirmed_bytes,checkpoint_us,terminal,incomplete,waiver_digest,waived_us
            FROM billing_deliveries WHERE organization=? AND period_start=? AND attempt>? ORDER BY attempt LIMIT ?",
            &[key(organization)?,Integer(period_start),Text(after.map(|i|i.to_string()).unwrap_or_default()),Integer(webhooks::PAGE as i64)])?;
        rows.rows
            .iter()
            .map(|row| {
                let [
                    Text(id),
                    Text(repo),
                    name,
                    Integer(epoch),
                    placement,
                    surface,
                    revision,
                    Integer(admitted),
                    Integer(export),
                    Integer(bytes),
                    Integer(checkpoint),
                    Integer(terminal),
                    Integer(incomplete),
                    digest,
                    waived,
                ] = row.as_slice()
                else {
                    return Err(Error::SchemaUnavailable);
                };
                let source = Source {
                    organization,
                    repository: uuid(repo)?,
                    repository_name: text(name)?,
                    ownership_epoch: *epoch,
                    placement_generation: number(placement)?,
                };
                Ok(Attempt {
                    source,
                    attempt: uuid(id)?,
                    surface: text(surface)?,
                    meter_revision: number(revision)?
                        .map(i32::try_from)
                        .transpose()
                        .map_err(|_| Error::SchemaUnavailable)?,
                    period_start,
                    admitted_at: *admitted,
                    export: *export == 1,
                    confirmed_bytes: *bytes,
                    checkpoint_us: *checkpoint,
                    terminal: *terminal == 1,
                    incomplete: *incomplete == 1,
                    waiver_digest: text(digest)?,
                    waived_us: number(waived)?,
                })
            })
            .collect()
    }
}

pub(crate) struct Pending;

impl Read for Pending {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 20;
    type Input = (Uuid, i64);
    type Output = Option<(Uuid, Uuid, String, i64, i64, i64)>;

    fn execute(ctx: &mut Transaction<'_>, (payer, start): Self::Input) -> Result<Self::Output> {
        let rows = ctx.query(
            "SELECT attempt,repository,surface,admitted_at,checkpoint_us/1000000,confirmed_bytes
            FROM billing_deliveries WHERE organization=? AND period_start=? AND meter_revision=?
            AND incomplete=1 AND export=0 ORDER BY checkpoint_us,attempt LIMIT 1",
            &[key(payer)?, Integer(start), Integer(METER_REVISION.into())],
        )?;
        match rows.rows.first().map(Vec::as_slice) {
            Some(
                [
                    Text(id),
                    Text(repo),
                    Text(s),
                    Integer(at),
                    Integer(checkpoint),
                    Integer(bytes),
                ],
            ) => Ok(Some((
                uuid(id)?,
                uuid(repo)?,
                s.clone(),
                *at,
                *checkpoint,
                *bytes,
            ))),
            None => Ok(None),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

// SQLite SUM uses signed 64-bit integers. Sum the two halves separately so
// a large export or an over-limit paid month cannot silently round via REAL.
fn total(hi: &SqlValue, lo: &SqlValue) -> Result<Option<String>> {
    match (hi, lo) {
        (Null, Null) => Ok(None),
        (Integer(h), Integer(l)) => Ok(Some(((i128::from(*h) << 32) + i128::from(*l)).to_string())),
        _ => Err(Error::SchemaUnavailable),
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Totals {
    pub download: Option<String>,
    pub export: Option<String>,
    pub observed: Option<i64>,
    pub incomplete: bool,
    pub open: bool,
}

pub(crate) struct Measure;

impl Read for Measure {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 21;
    type Input = (Uuid, i64, i64, i64);
    type Output = Totals;

    fn execute(
        ctx: &mut Transaction<'_>,
        (org, period, start, end): Self::Input,
    ) -> Result<Totals> {
        let rows=ctx.query("WITH items AS (
            SELECT *,export=0 AND admitted_at>=?3 AND admitted_at<?4 AS paid
            FROM billing_deliveries WHERE organization=?1 AND period_start=?2)
            SELECT sum(confirmed_bytes>>32) FILTER (WHERE paid),sum(confirmed_bytes&4294967295) FILTER (WHERE paid),
                sum(confirmed_bytes>>32) FILTER (WHERE export),sum(confirmed_bytes&4294967295) FILTER (WHERE export),
                max(checkpoint_us) FILTER (WHERE paid)/1000000,
                coalesce(max(CASE WHEN admitted_at<?3 THEN terminal=0 OR (confirmed_bytes>0 AND checkpoint_us>?3*1000000)
                    ELSE incomplete=1 OR meter_revision IS NOT ?5 OR admitted_at>=?4 END) FILTER (WHERE export=0),0)
                    OR EXISTS (SELECT 1 FROM billing_deliveries WHERE organization=?1 AND period_start<?2 AND export=0
                    AND admitted_at<?3 AND checkpoint_us>?3*1000000 AND (terminal=0 OR confirmed_bytes>0)),
                coalesce(max(terminal=0) FILTER (WHERE export=0),0) FROM items",
             &[key(org)?,Integer(period),Integer(start),Integer(end),Integer(METER_REVISION.into())])?;
        let Some([dh, dl, eh, el, observed, Integer(bad), Integer(open)]) =
            rows.rows.first().map(Vec::as_slice)
        else {
            return Err(Error::SchemaUnavailable);
        };
        Ok(Totals {
            download: total(dh, dl)?,
            export: total(eh, el)?,
            observed: number(observed)?,
            incomplete: *bad != 0,
            open: *open != 0,
        })
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct RepositoryUsageRow {
    pub repository: Uuid,
    pub name: Option<String>,
    pub bytes: Option<String>,
    pub export_bytes: Option<String>,
    pub git_bytes: Option<i64>,
    pub xet_bytes: Option<i64>,
    pub lfs_bytes: Option<i64>,
    pub observed_at: Option<i64>,
}

pub(crate) struct History;

impl Read for History {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 22;
    type Input = (Uuid, i64, Option<Uuid>);
    type Output = Vec<RepositoryUsageRow>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (org, period, after): Self::Input,
    ) -> Result<Self::Output> {
        let rows=ctx.query("WITH selected AS MATERIALIZED (
              SELECT repository FROM billing_deliveries WHERE organization=?1 AND period_start=?2 AND repository>?3
              UNION SELECT repository FROM billing_samples WHERE organization=?1 AND period_start=?2 AND repository>?3
              ORDER BY repository LIMIT ?4)
            SELECT r.repository,coalesce(s.repository_name,(SELECT repository_name FROM billing_deliveries
                WHERE organization=?1 AND period_start=?2 AND repository=r.repository AND repository_name IS NOT NULL ORDER BY attempt DESC LIMIT 1)),
                sum(d.confirmed_bytes>>32) FILTER (WHERE d.export=0),sum(d.confirmed_bytes&4294967295) FILTER (WHERE d.export=0),
                sum(d.confirmed_bytes>>32) FILTER (WHERE d.export=1),sum(d.confirmed_bytes&4294967295) FILTER (WHERE d.export=1),
                s.git_bytes,s.xet_bytes,s.lfs_bytes,s.observed_at
            FROM selected r LEFT JOIN billing_deliveries d ON d.organization=?1 AND d.period_start=?2 AND d.repository=r.repository
            LEFT JOIN billing_samples s ON s.organization=?1 AND s.period_start=?2 AND s.repository=r.repository
                AND (s.ownership_epoch,s.placement_generation)=(SELECT ownership_epoch,placement_generation FROM billing_samples
                 WHERE organization=?1 AND period_start=?2 AND repository=r.repository ORDER BY ownership_epoch DESC,placement_generation DESC LIMIT 1)
            GROUP BY r.repository ORDER BY r.repository",
            &[key(org)?,Integer(period),Text(after.map(|v|v.to_string()).unwrap_or_default()),Integer((crate::billing::history::PAGE+1) as i64)])?;
        rows.rows
            .iter()
            .map(|row| {
                let [Text(repo), name, dh, dl, eh, el, git, xet, lfs, observed] = row.as_slice()
                else {
                    return Err(Error::SchemaUnavailable);
                };
                Ok(RepositoryUsageRow {
                    repository: uuid(repo)?,
                    name: text(name)?,
                    bytes: total(dh, dl)?,
                    export_bytes: total(eh, el)?,
                    git_bytes: number(git)?,
                    xet_bytes: number(xet)?,
                    lfs_bytes: number(lfs)?,
                    observed_at: number(observed)?,
                })
            })
            .collect()
    }
}
