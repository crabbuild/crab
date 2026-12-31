//! Repository-owned reservations, immutable publication, restore holds and collection.
use super::*;
use crate::{
    actions::plan::cache::{prefixes, valid_key},
    cells::action_artifacts::{Artifact, MAX_ARCHIVE},
};
use permits::{Assignment, Authority, Evidence};

use crate::cells::repository::{integer, result_blob, result_u64_from_row};
use SqlValue::{Blob, Integer, Text};

const INSTALLED: &str = "actions/v1/cache-installed";
const WAKE: &str = "actions/v1/cache-wake";
pub(super) const MAX_ENTRIES: u64 = 512;
pub(super) const MAX_BYTES: u64 = 5 << 30;
// Leave room for new entries while storage deletes drain. The hard limits
// continue to include each delete.
const HEADROOM: u64 = 16;
#[cfg(not(test))]
const RETRY_MS: i64 = 60_000;
#[cfg(test)]
const RETRY_MS: i64 = 5_000;

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;

#[cfg(test)]
pub(in crate::cells::repository) use tests::Exercise;

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub(in crate::cells) struct Query {
    pub key: String,
    pub version: String,
    pub restore: String,
}

impl Query {
    fn scope(&self, run: &Run, trigger: &str, reference: &str) -> Result<String> {
        if !valid_key(&self.key)
            || self.version.len() != 64
            || prefixes(&self.restore).count() > 9
            || !prefixes(&self.restore).all(valid_key)
        {
            return Err(Error::RequestConflict);
        }
        // Scope comes from the verified assignment, never guest environment.
        let bytes = serde_json::to_vec(&(
            run.key.repository,
            run.owner_epoch,
            run.workflow,
            trigger,
            reference,
            &run.enrollment,
            &self.version,
        ))?;
        Ok(blake3::hash(&bytes).to_string())
    }

    // Nobody can pass values to a scheduled run, so its entries are as good as
    // those of a push. A workflow can warm its cache at night that way.
    fn own(&self, run: &Run) -> Result<String> {
        let trigger = match run.trigger() {
            "schedule" => "push",
            trigger => trigger,
        };
        self.scope(run, trigger, &run.reference)
    }

    // A pull request reads what pushes to its base branch saved. It saves
    // nothing itself, so it cannot change what others or its next commit read.
    fn readable(&self, run: &Run) -> Result<String> {
        match &run.pull {
            Some(pull) => self.scope(run, "push", &pull.base_ref),
            None => self.own(run),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub(in crate::cells) struct Entry {
    pub source: Key,
    pub archive: Artifact,
    pub key: String,
    scope: String,
    epoch: u32,
}

fn authorize(ctx: &mut Transaction<'_>, assignment: Assignment) -> Result<reports::Lease> {
    match Authority::execute(ctx, assignment)? {
        Some((Evidence::Catalog(child), lease))
            if child.state == cellule::sdk::containers::SandboxAllocationState::Ready =>
        {
            Ok(lease)
        }
        _ => Err(Error::AccessDenied),
    }
}

pub(super) fn installed(ctx: &Transaction<'_>) -> Result<bool> {
    Ok(ctx.document(INSTALLED)?.unwrap_or(false))
}

fn install(ctx: &Transaction<'_>) -> Result<()> {
    // Repositories that never save a cache need no table or periodic work.
    ctx.install_schema(
        "CREATE TABLE actions_cache (
        id BLOB PRIMARY KEY, source TEXT NOT NULL, job INTEGER NOT NULL, epoch INTEGER NOT NULL,
        scope TEXT NOT NULL, cache_key TEXT NOT NULL, bytes INTEGER NOT NULL,
        expires INTEGER NOT NULL, entry BLOB NOT NULL, published INTEGER,
        accessed INTEGER NOT NULL, held INTEGER NOT NULL DEFAULT 0,
        retired INTEGER NOT NULL DEFAULT 0, retry INTEGER
    );
    CREATE INDEX actions_cache_match ON actions_cache(scope,cache_key,published);
    CREATE INDEX actions_cache_source ON actions_cache(source);",
    )?;
    ctx.put_document(INSTALLED, &true)
}

fn object(id: Uuid) -> SqlValue {
    Blob(id.as_bytes().to_vec())
}

fn decode(row: &[SqlValue]) -> Result<Entry> {
    Ok(serde_json::from_slice(result_blob(row, 0)?)?)
}

pub(in crate::cells) struct Find;

impl Mutation for Find {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6120;
    type Input = (Assignment, Query);
    type Output = Option<Entry>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (assignment, query): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let scope = query.readable(&assignment.run)?;
        let until = authorize(ctx, assignment)?.deadline;
        Ok(MutationResult::Success(find(ctx, &scope, &query, until)?))
    }
}

fn find(ctx: &Transaction<'_>, scope: &str, query: &Query, until: i64) -> Result<Option<Entry>> {
    if !installed(ctx)? {
        return Ok(None);
    }
    // After its exact match, the key itself is the first prefix, as on GitHub.
    let key = query.key.as_str();
    for (i, key) in [key, key]
        .into_iter()
        .chain(prefixes(&query.restore))
        .enumerate()
    {
        // Literal prefixes, including SQLite wildcard characters. Publication
        // order chooses a restore candidate independently of eviction order.
        let found = ctx.query(
            "SELECT entry FROM actions_cache WHERE scope=?1
            AND published IS NOT NULL AND retry IS NULL AND expires>?2
            AND ((?3=0 AND cache_key=?4) OR (?3=1 AND substr(cache_key,1,length(?4))=?4))
            ORDER BY published DESC LIMIT 1",
            &[
                Text(scope.into()),
                Integer(ctx.now_ms()),
                Integer(i64::from(i != 0)),
                Text(key.into()),
            ],
        )?;
        if let Some(row) = found.rows.first() {
            let mut entry = decode(row)?;
            entry.archive.sealed = true;
            // A resumed step reopens the frozen object. Hold it for as long
            // as this job can run, even if the producer retires.
            ctx.query(
                "UPDATE actions_cache SET held=max(held,?),accessed=? WHERE id=?",
                &[
                    Integer(until),
                    Integer(ctx.now_ms()),
                    object(entry.archive.id),
                ],
            )?;
            rearm(ctx)?;
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

pub(in crate::cells) struct Reserve;

impl Mutation for Reserve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6119;
    type Input = (Assignment, Query, Artifact);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (assignment, query, archive): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let run = &assignment.run;
        if run.pull.is_some()
            || archive.job != assignment.job
            || archive.sealed
            || !archive.cache
            || !archive.name.is_empty()
            || archive.expires_ms <= ctx.now_ms()
            || !(1..=MAX_ARCHIVE).contains(&archive.bytes)
        {
            return Err(Error::RequestConflict);
        }
        let entry = Entry {
            source: run.key,
            archive,
            scope: query.own(run)?,
            key: query.key,
            epoch: run.owner_epoch,
        };
        authorize(ctx, assignment)?;
        Ok(MutationResult::Success(reserve(ctx, &entry)?))
    }
}

fn reserve(ctx: &Transaction<'_>, entry: &Entry) -> Result<bool> {
    if !installed(ctx)? {
        install(ctx)?;
    }
    let archive = &entry.archive;
    let prior = ctx.query(
        "SELECT entry FROM actions_cache WHERE id=?",
        &[object(archive.id)],
    )?;
    if let Some(row) = prior.rows.first() {
        return Ok(decode(row)? == *entry);
    }
    // Count failed and in-flight deletes until the provider and billing
    // both confirm cleanup. Do not refund space on an uncertain reply.
    let inserted = ctx.query(
        "INSERT INTO actions_cache
        (id,source,job,scope,cache_key,bytes,expires,entry,accessed,epoch)
        SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?12 WHERE
        (SELECT count(*) FROM actions_cache) < ?10 AND
        (SELECT coalesce(sum(bytes),0) FROM actions_cache) <= ?11 AND
        NOT EXISTS (SELECT 1 FROM actions_cache WHERE scope=?4 AND cache_key=?5
            AND published IS NOT NULL AND retry IS NULL AND expires>?9)",
        &[
            object(archive.id),
            Text(entry.source.name()),
            integer(archive.job as u64)?,
            Text(entry.scope.clone()),
            Text(entry.key.clone()),
            integer(archive.bytes)?,
            Integer(archive.expires_ms),
            Blob(serde_json::to_vec(entry)?),
            Integer(ctx.now_ms()),
            integer(MAX_ENTRIES)?,
            integer(MAX_BYTES - archive.bytes)?,
            Integer(i64::from(entry.epoch)),
        ],
    )?;
    if inserted.rows_affected == 0 {
        return Ok(false);
    }
    rearm(ctx)?;
    Ok(true)
}

// The first signed success wins. A competing or interrupted reservation
// remains invisible and becomes collectible when its own attempt retires.
pub(super) fn publish(ctx: &Transaction<'_>, source: Key, job: usize, ids: &[Uuid]) -> Result<()> {
    for &id in ids {
        let updated = ctx.query(
            "UPDATE actions_cache SET accessed=?1,
            published=CASE WHEN NOT EXISTS (SELECT 1 FROM actions_cache AS winner
                WHERE winner.scope=actions_cache.scope AND winner.cache_key=actions_cache.cache_key
                AND winner.published IS NOT NULL AND winner.retry IS NULL AND winner.expires>?1)
                THEN (SELECT coalesce(max(published),0)+1 FROM actions_cache) END
            WHERE id=?2 AND source=?3 AND job=?4 AND retired=0
            AND published IS NULL AND expires>?1",
            &[
                Integer(ctx.now_ms()),
                object(id),
                Text(source.name()),
                integer(job as u64)?,
            ],
        )?;
        if updated.rows_affected != 1 {
            return Err(Error::RequestConflict);
        }
    }
    Ok(())
}

pub(super) fn retire(ctx: &Transaction<'_>, source: Key) -> Result<()> {
    if installed(ctx)?
        && ctx
            .query(
                "UPDATE actions_cache SET retired=1 WHERE source=?",
                &[Text(source.name())],
            )?
            .rows_affected
            > 0
    {
        rearm(ctx)?;
    }
    Ok(())
}

pub(super) fn next(ctx: &Transaction<'_>) -> Result<Option<(i64, Uuid)>> {
    ctx.document(WAKE)
}

pub(super) fn rearm(ctx: &Transaction<'_>) -> Result<()> {
    // Pressure can select only retired, unheld entries. Exclude scheduled
    // deletes from the pressure calculation so retries cannot empty a cache.
    let pending = ctx.query(
        "SELECT count(*), coalesce(sum(bytes),0) FROM actions_cache WHERE retry IS NULL",
        &[],
    )?;
    let row = pending.rows.first().ok_or(Error::RequestConflict)?;
    let pressure = result_u64_from_row(row, 0)? > MAX_ENTRIES - HEADROOM
        || result_u64_from_row(row, 1)? > MAX_BYTES - HEADROOM * MAX_ARCHIVE;
    let next = ctx.query(
        "SELECT id,coalesce(retry,max(held,CASE WHEN published IS NULL THEN 0
            WHEN ?1 THEN min(expires,?2) ELSE expires END)) AS due
        FROM actions_cache WHERE retired=1 ORDER BY due,accessed,id LIMIT 1",
        &[Integer(i64::from(pressure)), Integer(ctx.now_ms())],
    )?;
    if let Some([SqlValue::Blob(bytes), SqlValue::Integer(at)]) =
        next.rows.first().map(Vec::as_slice)
    {
        let id = Uuid::from_slice(bytes).map_err(Error::sdk)?;
        ctx.put_document(WAKE, &((*at).max(ctx.now_ms()), id))?;
    } else if next.rows.is_empty() {
        ctx.delete_document(WAKE)?;
    } else {
        return Err(Error::RequestConflict);
    }
    schedule(ctx)
}

#[derive(Serialize, Deserialize, Clone, Copy)]
pub(crate) struct Collect {
    pub source: Key,
    pub epoch: u32,
    pub id: Uuid,
}

pub(in crate::cells) fn due(ctx: &Transaction<'_>) -> Result<Option<Collect>> {
    let Some((_, id)) = next(ctx)?.filter(|(at, _)| *at <= ctx.now_ms()) else {
        return Ok(None);
    };
    let saved = ctx.query(
        "SELECT entry FROM actions_cache WHERE id=? AND retired=1 AND held<=?",
        &[object(id), Integer(ctx.now_ms())],
    )?;
    let entry = decode(saved.rows.first().ok_or(Error::RequestConflict)?)?;
    ctx.query(
        "UPDATE actions_cache SET retry=? WHERE id=?",
        &[Integer(ctx.now_ms().saturating_add(RETRY_MS)), object(id)],
    )?;
    rearm(ctx)?;
    Ok(Some(Collect {
        source: entry.source,
        epoch: entry.epoch,
        id,
    }))
}

impl Mutation for Collect {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6121;
    type Input = Self;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, receipt: Self) -> Result<MutationResult<()>> {
        let removed = ctx.query(
            "DELETE FROM actions_cache WHERE id=? AND source=? AND epoch=? AND retry IS NOT NULL",
            &[
                object(receipt.id),
                Text(receipt.source.name()),
                Integer(i64::from(receipt.epoch)),
            ],
        )?;
        if removed.rows_affected == 1 {
            rearm(ctx)?;
        }
        Ok(MutationResult::Success(()))
    }
}
