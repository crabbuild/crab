//! Audit capture, cursor advancement and replayable inventory projection.
use super::*;
use SqlValue::{Integer, Text};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Event {
    pub action: String,
    pub event: Uuid,
    pub revision: i64,
    pub recorded_ms: i64,
    pub affected: Vec<(Uuid, i64)>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Page {
    pub next: String,
    pub events: Vec<Event>,
    pub observed_ms: i64,
}

pub(crate) type Legacy = (Uuid, Uuid, i64, String, Uuid, i64, i64, i64);

pub(super) fn record(
    ctx: &Transaction<'_>,
    organization: Uuid,
    e: &Event,
    observed: i64,
) -> Result<()> {
    for &(repository, epoch) in &e.affected {
        let saved=ctx.query("INSERT INTO billing_lifecycle(organization,repository,epoch,action,event,revision,recorded_ms,observed_ms)
            VALUES(?,?,?,?,?,?,?,?) ON CONFLICT DO UPDATE SET event=excluded.event
            WHERE event=excluded.event AND revision=excluded.revision AND recorded_ms=excluded.recorded_ms",
            &[key(organization)?,key(repository)?,Integer(epoch),Text(e.action.clone()),key(e.event)?,Integer(e.revision),Integer(e.recorded_ms),Integer(observed)])?;
        if saved.rows_affected != 1 {
            return Err(Error::Invalid("conflicting lifecycle evidence"));
        }
    }
    Ok(())
}

pub(crate) struct Replay;

impl Read for Replay {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 41;
    type Input = (Uuid, String);
    type Output = Option<Page>;

    fn execute(ctx: &mut Transaction<'_>, (org, previous): Self::Input) -> Result<Self::Output> {
        let rows=ctx.query("SELECT next,events,observed_ms FROM billing_catalog_projection WHERE organization=? AND previous=?",
            &[key(org)?,Text(previous)])?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Text(next), Text(events), Integer(ms)]) => Ok(Some(Page {
                next: next.clone(),
                events: serde_json::from_str(events)?,
                observed_ms: *ms,
            })),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Advance;

impl Mutation for Advance {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 56;
    type Input = (Uuid, String, String, Vec<Event>);
    type Output = Option<i64>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (org, previous, next, events): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        ctx.query("INSERT INTO billing_catalog_cursors(organization,cursor) VALUES(?,'{}') ON CONFLICT DO NOTHING",&[key(org)?])?;
        if ctx
            .query(
                "UPDATE billing_catalog_cursors SET cursor=? WHERE organization=? AND cursor=?",
                &[Text(next.clone()), key(org)?, Text(previous.clone())],
            )?
            .rows_affected
            != 1
        {
            return Ok(MutationResult::Rejected(None));
        }
        let observed = ctx.now_ms();
        for e in &events {
            record(ctx, org, e, observed)?;
        }
        ctx.query("INSERT INTO billing_catalog_projection(organization,previous,next,events,observed_ms) VALUES(?,?,?,?,?)",
            &[key(org)?,Text(previous),Text(next),Text(serde_json::to_string(&events)?),Integer(observed)])?;
        Ok(MutationResult::Success(Some(observed)))
    }
}
