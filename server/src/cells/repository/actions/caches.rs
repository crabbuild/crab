//! Let writers inspect and remove published caches. The native action pin
//! hashes `cache.rs`, so an edit there would retire signed approvals.
use super::*;
use crate::cells::repository::{integer, result_blob, result_u64_from_row};
use SqlValue::{Blob, Integer};

#[derive(Deserialize, Serialize)]
pub(crate) struct List {
    pub epoch: u32,
    pub before: Option<i64>,
    pub limit: usize,
}

impl Read for List {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6122;
    type Input = Self;
    type Output = serde_json::Value;

    fn execute(ctx: &mut Transaction<'_>, request: Self) -> Result<Self::Output> {
        if !(1..=20).contains(&request.limit) {
            return Err(Error::Invalid("Invalid cache page size"));
        }
        let mut caches = Vec::new();
        let mut next = None;
        let (mut entries, mut bytes) = (0, 0);
        if cache::installed(ctx)? {
            // The quota also covers unpublished saves and pending deletes.
            let usage = ctx.query(
                "SELECT count(*),coalesce(sum(bytes),0) FROM actions_cache",
                &[],
            )?;
            let row = usage.rows.first().ok_or(Error::RequestConflict)?;
            (entries, bytes) = (result_u64_from_row(row, 0)?, result_u64_from_row(row, 1)?);
            let page = ctx.query(
                "SELECT entry,accessed,expires,published FROM actions_cache
                WHERE epoch=?1 AND published<?2 AND retry IS NULL AND expires>?3
                ORDER BY published DESC LIMIT ?4",
                &[
                    Integer(i64::from(request.epoch)),
                    Integer(request.before.unwrap_or(i64::MAX)),
                    Integer(ctx.now_ms()),
                    integer(request.limit as u64 + 1)?,
                ],
            )?;
            for (offset, row) in page.rows.iter().enumerate() {
                if offset == request.limit {
                    next = Some(result_u64_from_row(&page.rows[offset - 1], 3)?);
                    break;
                }
                let entry: cache::Entry = serde_json::from_slice(result_blob(row, 0)?)?;
                // The producing run identifies who shares this entry. Jobs
                // reuse it only for the same workflow, event and ref.
                let run = Lookup::execute(ctx, entry.source.run)?.map(|saved| {
                    serde_json::json!({
                        "id":entry.source.run, "attempt":entry.source.attempt,
                        "path":saved.run.path, "event":saved.run.trigger(),
                        "reference":saved.run.reference
                    })
                });
                caches.push(serde_json::json!({
                    "id":entry.archive.id, "key":entry.key, "bytes":entry.archive.bytes,
                    "last_used_ms":result_u64_from_row(row, 1)?,
                    "expires_ms":result_u64_from_row(row, 2)?, "run":run
                }));
            }
        }
        Ok(serde_json::json!({
            "caches":caches, "next":next,
            "usage":{"entries":entries, "bytes":bytes,
                "max_entries":cache::MAX_ENTRIES, "max_bytes":cache::MAX_BYTES}
        }))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Remove {
    pub epoch: u32,
    pub id: Uuid,
}

impl Mutation for Remove {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6122;
    type Input = Self;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, request: Self) -> Result<MutationResult<bool>> {
        if !cache::installed(ctx)? {
            return Ok(MutationResult::Success(false));
        }
        // Expire the entry so later jobs miss and can save its key again.
        // Collection still waits for the producer and any active restore.
        let removed = ctx
            .query(
                "UPDATE actions_cache SET expires=?1 WHERE id=?2 AND epoch=?3
                AND published IS NOT NULL AND retry IS NULL AND expires>?1",
                &[
                    Integer(ctx.now_ms()),
                    Blob(request.id.as_bytes().to_vec()),
                    Integer(i64::from(request.epoch)),
                ],
            )?
            .rows_affected
            == 1;
        if removed {
            cache::rearm(ctx)?;
        }
        Ok(MutationResult::Success(removed))
    }
}
