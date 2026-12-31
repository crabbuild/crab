//! Multipart fences and manual recovery share the reservation transaction.
use super::{uploads::Ticket, *};
use crate::billing::uploads::{Pending, Review};
use SqlValue::{Blob, Integer, Null, Text};

fn id(bytes: &[u8]) -> Result<Uuid> {
    Uuid::from_slice(bytes).map_err(|_| Error::SchemaUnavailable)
}

pub(crate) struct Outstanding;

impl Read for Outstanding {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 7;
    type Input = (Uuid, Option<Uuid>);
    type Output = Option<Pending>;

    fn execute(ctx: &mut Transaction<'_>, (payer, worker): Self::Input) -> Result<Self::Output> {
        let rows = ctx.query(
            "SELECT worker,attempt,repository,started_at_ms,reserved_bytes,multipart,part_key
             FROM billing_uploads WHERE organization=? AND (?2 IS NULL OR worker=?2)
               AND stored=0 ORDER BY started_at_ms,attempt LIMIT 1",
            &[key(payer)?, worker.map(key).transpose()?.unwrap_or(Null)],
        )?;
        let Some(row) = rows.rows.into_iter().next() else {
            return Ok(None);
        };
        let [
            Blob(worker),
            Blob(attempt),
            Blob(repository),
            Integer(started),
            Integer(reserved_bytes),
            parent,
            part,
        ] = <[_; 7]>::try_from(row).map_err(|_| Error::SchemaUnavailable)?
        else {
            return Err(Error::SchemaUnavailable);
        };
        let (multipart, part_key) = match (parent, part) {
            (Null, Null) => (None, None),
            (Blob(parent), Text(part)) => (Some(id(&parent)?), Some(part)),
            _ => return Err(Error::SchemaUnavailable),
        };
        Ok(Some(Pending {
            worker: id(&worker)?,
            attempt: id(&attempt)?,
            repository: id(&repository)?,
            started_at: started / 1000,
            reserved_bytes,
            multipart,
            part_key,
        }))
    }
}

pub(crate) struct Recover;

impl Mutation for Recover {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 21;
    type Input = (Uuid, Review);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (payer, review): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let args = [
            key(payer)?,
            key(review.worker)?,
            key(review.attempt)?,
            Integer(review.reserved_bytes),
            review.multipart.map(key).transpose()?.unwrap_or(Null),
            Text(review.audit_digest),
            Integer(ctx.now_ms()),
        ];
        let saved=ctx.query("INSERT INTO billing_recoveries
            SELECT attempt,organization,repository,worker,reserved_bytes,multipart,part_key,started_at_ms,?6,?7
            FROM billing_uploads WHERE organization=?1 AND worker=?2 AND attempt=?3
            AND reserved_bytes=?4 AND multipart IS ?5 AND stored=0",&args)?;
        if saved.rows_affected == 0 {
            let old = ctx.query(
                "SELECT 1 FROM billing_recoveries WHERE organization=? AND worker=? AND attempt=?
                                AND reserved_bytes=? AND multipart IS ? AND audit_digest=?",
                &args[..6],
            )?;
            return Ok(MutationResult::Success(!old.rows.is_empty()));
        }
        // A failed part PUT can still have reached the provider. Only the
        // writer slot is free until the fenced provider cleanup succeeds.
        let change = if review.multipart.is_some() {
            "UPDATE billing_uploads SET stored=1 WHERE attempt=?"
        } else {
            "DELETE FROM billing_uploads WHERE attempt=?"
        };
        ctx.query(change, &args[2..3])?;
        Ok(MutationResult::Success(true))
    }
}

pub(crate) struct Sessions;

impl Read for Sessions {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 8;
    type Input = Vec<Uuid>;
    type Output = Vec<(Uuid, bool)>;

    fn execute(ctx: &mut Transaction<'_>, uploads: Self::Input) -> Result<Self::Output> {
        let mut sessions = Vec::new();
        for upload in uploads {
            let rows = ctx.query(
                "SELECT closing FROM billing_multipart WHERE upload=?",
                &[key(upload)?],
            )?;
            if let Some([Integer(closing)]) = rows.rows.first().map(Vec::as_slice) {
                sessions.push((upload, *closing == 1));
            }
        }
        Ok(sessions)
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Part {
    Open {
        payer: Uuid,
        repository: Uuid,
        upload: Uuid,
        initiated: i64,
    },
    Prune(i64),
    Close(Uuid),
    Release(Uuid),
    Bind(Ticket, Uuid, String),
    Retain(Ticket, Uuid, i64),
}

pub(crate) struct Multipart;

impl Mutation for Multipart {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 22;
    type Input = Part;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, input: Part) -> Result<MutationResult<bool>> {
        match input {
            Part::Open {
                payer,
                repository,
                upload,
                initiated,
            } => {
                ctx.query("INSERT INTO billing_multipart(upload,organization,repository,initiated)
                    SELECT ?,organization,?,? FROM billing_payers WHERE organization=? AND max_concurrent IS NOT NULL",
                    &[key(upload)?,key(repository)?,Integer(initiated),key(payer)?])?;
            }
            Part::Prune(cutoff) => {
                ctx.query(
                    "DELETE FROM billing_multipart WHERE upload IN (
                    SELECT upload FROM billing_multipart WHERE initiated<? AND NOT EXISTS (
                        SELECT 1 FROM billing_uploads WHERE multipart=upload)
                    ORDER BY initiated,upload LIMIT 64)",
                    &[Integer(cutoff)],
                )?;
            }
            Part::Close(upload) => {
                // Commit the fence even when the worker must retry cleanup.
                let args = [key(upload)?];
                ctx.query(
                    "UPDATE billing_multipart SET closing=1 WHERE upload=?",
                    &args,
                )?;
                let busy = ctx.query(
                    "SELECT 1 FROM billing_uploads WHERE multipart=? AND stored=0 LIMIT 1",
                    &args,
                )?;
                return Ok(MutationResult::Success(busy.rows.is_empty()));
            }
            Part::Release(upload) => {
                ctx.query(
                    "DELETE FROM billing_multipart WHERE upload=?1 AND closing=1 AND NOT EXISTS (
                    SELECT 1 FROM billing_uploads WHERE multipart=?1 AND stored=0)",
                    &[key(upload)?],
                )?;
            }
            Part::Bind(ticket, upload, part) => {
                let [attempt, repo, worker, payer] = ticket.keys()?;
                let bound = ctx.query(
                    "UPDATE billing_uploads SET multipart=?1,part_key=?2 WHERE attempt=?3
                    AND repository=?4 AND worker=?5 AND organization=?6 AND multipart IS NULL
                    AND EXISTS(SELECT 1 FROM billing_multipart WHERE upload=?1 AND organization=?6
                        AND repository=?4 AND closing=0)",
                    &[key(upload)?, Text(part), attempt, repo, worker, payer],
                )?;
                return Ok(MutationResult::Success(bound.rows_affected == 1));
            }
            Part::Retain(ticket, upload, bytes) => {
                let [attempt, repo, worker, payer] = ticket.keys()?;
                let stored = ctx.query(
                    "UPDATE billing_uploads SET stored=1,reserved_bytes=?1 WHERE multipart=?2
                    AND attempt=?3 AND repository=?4 AND worker=?5 AND organization=?6
                    AND stored=0 AND reserved_bytes>=?1 RETURNING part_key",
                    &[
                        Integer(bytes),
                        key(upload)?,
                        attempt.clone(),
                        repo,
                        worker,
                        payer,
                    ],
                )?;
                let Some([Text(part)]) = stored.rows.first().map(Vec::as_slice) else {
                    return Ok(MutationResult::Success(false));
                };
                // Only identical keys replace prior custody. Different content
                // remains charged until provider cleanup removes every version.
                ctx.query("DELETE FROM billing_uploads WHERE multipart=? AND part_key=? AND stored=1 AND attempt<>?",
                    &[key(upload)?,Text(part.clone()),attempt])?;
            }
        }
        Ok(MutationResult::Success(true))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Imported {
    Limits(Uuid, i32, i64),
    Session(Uuid, Uuid, Uuid, i64, bool),
    Reservation {
        ticket: Ticket,
        started: i64,
        bytes: i64,
        parent: Option<Uuid>,
        part: Option<String>,
        stored: bool,
    },
    Recovery {
        ticket: Ticket,
        started: i64,
        bytes: i64,
        parent: Option<Uuid>,
        part: Option<String>,
        digest: String,
        recovered: i64,
    },
}

pub(crate) struct ImportUploads;

impl Mutation for ImportUploads {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 23;
    type Input = Vec<Imported>;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, rows: Self::Input) -> Result<MutationResult<()>> {
        // A slower startup must not resurrect a released ticket after a
        // peer finishes migration and starts serving requests.
        if !ctx
            .query("SELECT 1 FROM billing_import WHERE traffic_ready=1", &[])?
            .rows
            .is_empty()
        {
            return Ok(MutationResult::Success(()));
        }
        for row in rows {
            match row {
                Imported::Limits(payer, slots, bytes) => {
                    ctx.query("INSERT INTO billing_payers(organization,max_concurrent,staging_bytes) VALUES(?,?,?)
                        ON CONFLICT(organization) DO UPDATE SET max_concurrent=excluded.max_concurrent,staging_bytes=excluded.staging_bytes",
                        &[key(payer)?,Integer(i64::from(slots)),Integer(bytes)])?;
                }
                Imported::Session(parent, payer, repo, started, closing) => {
                    ctx.query("INSERT INTO billing_multipart(upload,organization,repository,initiated,closing) VALUES(?,?,?,?,?)
                        ON CONFLICT(upload) DO NOTHING",&[key(parent)?,key(payer)?,key(repo)?,Integer(started),Integer(i64::from(closing))])?;
                }
                Imported::Reservation {
                    ticket,
                    started,
                    bytes,
                    parent,
                    part,
                    stored,
                } => {
                    let [attempt, repo, worker, payer] = ticket.keys()?;
                    ctx.query("INSERT INTO billing_uploads(attempt,organization,repository,worker,started_at_ms,reserved_bytes,multipart,part_key,stored)
                        VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT(attempt) DO NOTHING",
                        &[attempt,payer,repo,worker,Integer(started),Integer(bytes),parent.map(key).transpose()?.unwrap_or(Null),
                            part.map_or(Null,Text),Integer(i64::from(stored))])?;
                }
                Imported::Recovery {
                    ticket,
                    started,
                    bytes,
                    parent,
                    part,
                    digest,
                    recovered,
                } => {
                    let [attempt, repo, worker, payer] = ticket.keys()?;
                    ctx.query("INSERT INTO billing_recoveries VALUES(?,?,?,?,?,?,?,?,?,?) ON CONFLICT(attempt) DO NOTHING",
                        &[attempt,payer,repo,worker,Integer(bytes),parent.map(key).transpose()?.unwrap_or(Null),
                            part.map_or(Null,Text),Integer(started),Text(digest),Integer(recovered)])?;
                }
            }
        }
        Ok(MutationResult::Success(()))
    }
}
