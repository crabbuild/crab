//! Repository history retirement, capture pruning and resumable storage sweeps.
use super::*;
use SqlValue::{Integer, Null, Text};
use physical::Target;

pub(crate) const GRACE_SECONDS: u64 = 24 * 60 * 60;

#[derive(Serialize, Deserialize, PartialEq)]
pub(crate) struct Job {
    pub organization: Uuid,
    pub epoch: i64,
    pub placement: i64,
    pub before: String,
    pub fence: String,
    pub expires_at: i64,
    pub keep_last: i32,
    pub entered: String,
    pub retired: String,
    pub released: String,
}

#[derive(Serialize, Deserialize, PartialEq)]
pub(crate) struct Record {
    pub job: Job,
    pub created_us: i64,
    pub state: String,
    pub pruned_ms: Option<i64>,
    pub reclamation: Option<String>,
    pub finished_ms: Option<i64>,
    pub retry_ms: i64,
    pub reclaimed_ms: Option<i64>,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Find {
    Before(String),
    Latest,
    Busy,
    Queued,
    Prune(i64),
    Sweep(i64),
    Due(i64),
}

pub(crate) struct Lookup;

impl Read for Lookup {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 77;
    type Input = (Uuid, Find);
    type Output = Option<Record>;

    fn execute(ctx: &mut Transaction<'_>, (repo, find): Self::Input) -> Result<Self::Output> {
        let mut args = vec![key(repo)?];
        let selector = match find {
            Find::Before(before) => {
                args.push(Text(before));
                "AND before_digest=?2"
            }
            Find::Latest => "ORDER BY created_us DESC,before_digest LIMIT 1",
            Find::Busy => "AND (state='queued' OR reclamation IS NOT NULL)",
            Find::Queued => "AND state='queued'",
            Find::Prune(g) => {
                args.push(Integer(g));
                "AND generation=?2 AND state='applied' AND pruned_ms IS NULL ORDER BY created_us,before_digest LIMIT 1"
            }
            Find::Sweep(g) => {
                args.push(Integer(g));
                "AND generation=?2 AND reclamation IS NOT NULL"
            }
            Find::Due(g) => {
                let now = ctx.now_ms();
                args.extend([
                    Integer(g),
                    Integer(now),
                    Integer(now - GRACE_SECONDS as i64 * 1000),
                ]);
                // Even an older job must wait until every newly retired root in
                // the placement has passed its full reader grace period.
                "AND generation=?2 AND reclaimed_ms IS NULL AND retry_ms<=?3 AND pruned_ms<=?4
                AND NOT EXISTS (SELECT 1 FROM billing_history_jobs WHERE repository=?1
                    AND (state='queued' OR reclamation IS NOT NULL OR
                    (generation=?2 AND state='applied' AND (pruned_ms IS NULL OR pruned_ms>?4))))
                ORDER BY pruned_ms,before_digest LIMIT 1"
            }
        };
        let rows = ctx.query(
            &format!(
                "SELECT job,created_us,state,pruned_ms,reclamation,finished_ms,retry_ms,reclaimed_ms
                FROM billing_history_jobs WHERE repository=?1 {selector}"
            ),
            &args,
        )?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some(
                [
                    Text(job),
                    Integer(created),
                    Text(state),
                    pruned,
                    plan,
                    finished,
                    Integer(retry),
                    reclaimed,
                ],
            ) => Ok(Some(Record {
                job: serde_json::from_str(job)?,
                created_us: *created,
                state: state.clone(),
                pruned_ms: usage::number(pruned)?,
                reclamation: usage::text(plan)?,
                finished_ms: usage::number(finished)?,
                retry_ms: *retry,
                reclaimed_ms: usage::number(reclaimed)?,
            })),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Applied;

impl Read for Applied {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 78;
    type Input = (Uuid, i64, String);
    type Output = Vec<Job>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (repo, generation, after): Self::Input,
    ) -> Result<Self::Output> {
        ctx.query(
            "SELECT job FROM billing_history_jobs WHERE repository=? AND generation=? AND state='applied'
            AND before_digest>? ORDER BY before_digest LIMIT 64",
            &[key(repo)?, Integer(generation), Text(after)],
        )?
        .rows
        .into_iter()
        .map(|r| match r.as_slice() {
            [Text(s)] => Ok(serde_json::from_str(s)?),
            _ => Err(Error::SchemaUnavailable),
        })
        .collect()
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Change {
    Import(Record),
    Queue(Job),
    Supersede(String),
    Apply(String, Uuid, i64),
    Prune(String),
    Plan(i64, String, String),
    Finish(String, String),
    Release(Target, String, String),
    #[cfg(test)]
    Age,
    #[cfg(test)]
    Retry,
}

pub(crate) struct Update;

impl Mutation for Update {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 81;
    type Input = (Uuid, Change);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (repo, change): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let id = key(repo)?;
        let now = ctx.now_ms();
        let saved = match change {
            Change::Import(record) => {
                let job = &record.job;
                if Imported::execute(ctx, ())? {
                    return Ok(MutationResult::Success(false));
                }
                if let Some(existing) = Lookup::execute(ctx, (repo, Find::Before(job.before.clone())))? {
                    return Ok(MutationResult::Success(existing == record));
                }
                ctx.query(
                    "INSERT INTO billing_history_jobs(repository,before_digest,generation,job,created_us,state,pruned_ms,
                    reclamation,finished_ms,retry_ms,reclaimed_ms)
                VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                    &[
                        id,
                        Text(job.before.clone()),
                        Integer(job.placement),
                        Text(serde_json::to_string(job)?),
                        Integer(record.created_us),
                        Text(record.state),
                        record.pruned_ms.map_or(Null, Integer),
                        record.reclamation.map_or(Null, Text),
                        record.finished_ms.map_or(Null, Integer),
                        Integer(record.retry_ms),
                        record.reclaimed_ms.map_or(Null, Integer),
                    ],
                )?
            }
            Change::Queue(job) => {
                let digests = [&job.before, &job.fence, &job.entered, &job.retired, &job.released];
                if job.epoch < 0
                    || job.keep_last <= 0
                    || job.expires_at <= 0
                    || job.organization.is_nil()
                    || digests.iter().any(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
                {
                    return Err(Error::Invalid("invalid history retirement"));
                }
                ctx.query(
                    "INSERT INTO billing_history_jobs(repository,before_digest,generation,job,created_us,state)
                    VALUES(?,?,?,?,?,'queued') ON CONFLICT DO NOTHING",
                    &[id, Text(job.before.clone()), Integer(job.placement), Text(serde_json::to_string(&job)?), Integer(now * 1000)],
                )?
            }
            Change::Supersede(before) => ctx.query(
                "UPDATE billing_history_jobs SET state='superseded'
                WHERE repository=? AND before_digest=? AND state='queued'",
                &[id, Text(before)],
            )?,
            Change::Apply(before, baseline, through) => {
                let Some(r) = Lookup::execute(ctx, (repo, Find::Queued))? else {
                    return Ok(MutationResult::Success(false));
                };
                if r.job.before != before || payload::AppliedRoot::execute(ctx, (baseline, r.job.released, through))?.is_none() {
                    return Ok(MutationResult::Success(false));
                }
                ctx.query(
                    "UPDATE billing_history_jobs SET state='applied' WHERE repository=? AND before_digest=? AND state='queued'",
                    &[id, Text(before)],
                )?
            }
            Change::Prune(before) => ctx.query(
                "UPDATE billing_history_jobs SET pruned_ms=?
                WHERE repository=? AND before_digest=? AND state='applied' AND pruned_ms IS NULL",
                &[Integer(now), id, Text(before)],
            )?,
            Change::Plan(g, before, plan) => {
                if Lookup::execute(ctx, (repo, Find::Due(g)))?.is_none_or(|r| r.job.before != before) {
                    return Ok(MutationResult::Success(false));
                }
                ctx.query("UPDATE billing_history_jobs SET reclamation=? WHERE repository=? AND before_digest=?", &[Text(plan), id, Text(before)])?
            }
            Change::Finish(before, digest) => ctx.query(
                "UPDATE billing_history_jobs SET finished_ms=?
                WHERE repository=? AND before_digest=? AND json_extract(reclamation,'$.entered')=?",
                &[Integer(now), id, Text(before), Text(digest)],
            )?,
            Change::Release(scope, before, digest) => {
                // Keep the exact sweep fence recoverable until each deletion
                // dispatch has been resolved in the capacity ledger.
                if scope.repository != repo || !physical::Pending::execute(ctx, (scope, digest.clone()))?.is_empty() {
                    return Ok(MutationResult::Success(false));
                }
                ctx.query(
                    "UPDATE billing_history_jobs SET reclaimed_ms=finished_ms,retry_ms=?,finished_ms=NULL,reclamation=NULL
                    WHERE repository=? AND before_digest=? AND generation=? AND json_extract(reclamation,'$.entered')=?
                    AND json_extract(reclamation,'$.organization')=? AND json_extract(reclamation,'$.epoch')=?",
                    &[
                        Integer(now + 600_000),
                        id,
                        Text(before),
                        Integer(scope.generation),
                        Text(digest),
                        Text(scope.organization.to_string()),
                        Integer(scope.epoch),
                    ],
                )?
            }
            #[cfg(test)]
            Change::Age => ctx.query("UPDATE billing_history_jobs SET pruned_ms=? WHERE repository=? AND pruned_ms IS NOT NULL", &[Integer(now - 172_800_000), id])?,
            #[cfg(test)]
            Change::Retry => ctx.query("UPDATE billing_history_jobs SET retry_ms=0 WHERE repository=?", &[id])?,
        };
        Ok(MutationResult::Success(saved.rows_affected == 1))
    }
}

pub(crate) struct Imported;

impl Read for Imported {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 79;
    type Input = ();
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<bool> {
        Ok(!ctx
            .query("SELECT 1 FROM billing_import WHERE history_ready=1", &[])?
            .rows
            .is_empty())
    }
}

pub(crate) struct Mark;

impl Mutation for Mark {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 82;
    type Input = (Target, String, String, Vec<String>);
    type Output = physical::Outcome;

    fn execute(
        ctx: &mut Transaction<'_>,
        (scope, before, digest, keys): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        // A retry can race admission of another plan for the same job.
        // Check the exact native fence in the transaction that marks claims.
        let active = ctx.query(
            "SELECT 1 FROM billing_history_jobs WHERE repository=? AND generation=? AND before_digest=?
            AND json_extract(reclamation,'$.entered')=? AND json_extract(reclamation,'$.organization')=?
            AND json_extract(reclamation,'$.epoch')=? AND finished_ms IS NULL",
            &[
                key(scope.repository)?,
                Integer(scope.generation),
                Text(before),
                Text(digest.clone()),
                Text(scope.organization.to_string()),
                Integer(scope.epoch),
            ],
        )?;
        if active.rows.is_empty() {
            return Ok(MutationResult::Rejected(physical::Outcome::Conflict));
        }
        physical::Apply::execute(ctx, (scope, physical::Change::Mark(keys, digest)))
    }
}
