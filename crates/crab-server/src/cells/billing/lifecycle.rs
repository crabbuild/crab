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
        // Serialize creation with the audit page. A late creator sees the
        // event even when the inventory did not exist when it was recorded.
        if matches!(e.action.as_str(), "deleted" | "transferred_out") {
            ctx.query("UPDATE billing_inventory SET retired=? WHERE organization=? AND repository=? AND epoch=? AND retired IS NULL",
                &[key(e.event)?,key(organization)?,key(repository)?,Integer(epoch)])?;
        }
        if saved.rows_affected != 1 {
            return Err(Error::Invalid("conflicting lifecycle evidence"));
        }
    }
    Ok(())
}

pub(crate) struct Head;

impl Read for Head {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 50;
    type Input = Uuid;
    type Output = String;

    fn execute(ctx: &mut Transaction<'_>, org: Uuid) -> Result<String> {
        let cursor = ctx.query(
            "SELECT cursor FROM billing_catalog_cursors WHERE organization=?",
            &[key(org)?],
        )?;
        Ok(match cursor.rows.first().map(Vec::as_slice) {
            None => "{}".to_owned(),
            Some([Text(value)]) => value.clone(),
            _ => return Err(Error::SchemaUnavailable),
        })
    }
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

#[derive(Serialize, Deserialize, Debug)]
pub(crate) struct Record {
    pub repository: Uuid,
    pub ownership_epoch: i64,
    pub action: String,
    pub event: Uuid,
    pub revision: i64,
    pub recorded_at_ms: i64,
    pub observed_by_ms: i64,
    pub committed_ms: Option<i64>,
}

impl Record {
    pub(crate) fn outgoing(&self) -> bool {
        matches!(self.action.as_str(), "deleted" | "transferred_out")
    }
}

#[derive(Serialize, Deserialize, Clone, Copy)]
pub(crate) enum Scope {
    Payer(Uuid),
    Repository(Uuid, Uuid),
    Epoch(Uuid, Uuid, i64),
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Batch {
    pub cursor: String,
    pub rows: Vec<Record>,
}

pub(crate) struct List;

impl Read for List {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 46;
    type Input = (Scope, Option<(Uuid, i64, String)>);
    type Output = Batch;

    fn execute(ctx: &mut Transaction<'_>, (scope, after): Self::Input) -> Result<Batch> {
        use SqlValue::Blob;
        let (org, lower, upper, first, last) = match scope {
            Scope::Payer(org) => (org, Uuid::nil(), Uuid::from_u128(u128::MAX), 0, i64::MAX),
            Scope::Repository(org, repo) => (org, repo, repo, 0, i64::MAX),
            Scope::Epoch(org, repo, epoch) => (org, repo, repo, epoch, epoch),
        };
        let (repo, epoch, action) = after.unwrap_or((lower, first, String::new()));
        let cursor = Head::execute(ctx, org)?;
        // A transfer clock must fit both observations, even when only one
        // side of the transfer is in the requested payer's inventory.
        let result = ctx.query(
            "SELECT repository,epoch,action,event,revision,recorded_ms,
            min(observed_ms,coalesce((SELECT min(other.observed_ms) FROM billing_lifecycle other
                WHERE other.repository=l.repository AND other.event=l.event
                  AND other.action IN ('transferred_out','transferred_in')),observed_ms)),
            (SELECT committed_ms FROM billing_storage_transfers t WHERE t.event=l.event AND t.repository=l.repository)
            FROM billing_lifecycle l WHERE organization=?1
              AND (repository,epoch,action)>(?2,?3,?4) AND (repository,epoch)<=(?5,?6)
            ORDER BY repository,epoch,action LIMIT ?7",
            &[
                key(org)?,
                Blob(repo.as_bytes().to_vec()),
                Integer(epoch),
                Text(action),
                key(upper)?,
                Integer(last),
                Integer(webhooks::PAGE as i64),
            ],
        )?;
        let mut rows = Vec::with_capacity(result.rows.len());
        for row in result.rows {
            let [
                Blob(repo),
                Integer(epoch),
                Text(action),
                Blob(event),
                Integer(revision),
                Integer(recorded),
                Integer(observed),
                committed,
            ] = row.as_slice()
            else {
                return Err(Error::SchemaUnavailable);
            };
            rows.push(Record {
                repository: Uuid::from_slice(repo).map_err(|_| Error::SchemaUnavailable)?,
                ownership_epoch: *epoch,
                action: action.clone(),
                event: Uuid::from_slice(event).map_err(|_| Error::SchemaUnavailable)?,
                revision: *revision,
                recorded_at_ms: *recorded,
                observed_by_ms: *observed,
                committed_ms: usage::number(committed)?,
            });
        }
        Ok(Batch { cursor, rows })
    }
}

// Recovery reads a single snapshot for a whole page of prepared transfers.
pub(crate) struct Departed;

impl Read for Departed {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 51;
    type Input = Vec<(Uuid, Uuid, i64)>;
    type Output = Vec<Uuid>;

    fn execute(ctx: &mut Transaction<'_>, epochs: Self::Input) -> Result<Self::Output> {
        if epochs.is_empty() {
            return Ok(Vec::new());
        }
        if epochs.len() > webhooks::PAGE {
            return Err(Error::Invalid("too many transfer epochs"));
        }
        let values = std::iter::repeat_n("(?,?,?)", epochs.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "WITH prepared(org,repo,num) AS (VALUES {values})
            SELECT repo FROM prepared CROSS JOIN billing_lifecycle
            WHERE organization=org AND repository=repo AND epoch=num AND action='transferred_out'"
        );
        let mut args = Vec::with_capacity(3 * epochs.len());
        for (org, repo, epoch) in epochs {
            args.extend([key(org)?, key(repo)?, Integer(epoch)])
        }
        ctx.query(&sql, &args)?
            .rows
            .into_iter()
            .map(|r| match r.as_slice() {
                [SqlValue::Blob(id)] => Uuid::from_slice(id).map_err(|_| Error::SchemaUnavailable),
                _ => Err(Error::SchemaUnavailable),
            })
            .collect()
    }
}

#[cfg(test)]
pub(crate) struct Backdate;

#[cfg(test)]
impl Mutation for Backdate {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 60;
    type Input = (Uuid, i64, i64);
    type Output = u64;

    fn execute(
        ctx: &mut Transaction<'_>,
        (event, at, delay): Self::Input,
    ) -> Result<MutationResult<u64>> {
        let saved=ctx.query("UPDATE billing_lifecycle SET recorded_ms=?1,observed_ms=?1+?2*(1+(action='transferred_in')) WHERE event=?3",
            &[Integer(at),Integer(delay),key(event)?])?;
        Ok(MutationResult::Success(saved.rows_affected))
    }
}
