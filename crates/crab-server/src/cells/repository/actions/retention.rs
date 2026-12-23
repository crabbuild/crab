//! Freeze source use before giving up the commits of a terminal run.
use super::*;

const PREFIX: &str = "actions/v1/expiry/";
#[cfg(not(test))]
pub(super) const RETRY_MS: i64 = 3_600_000;
#[cfg(test)]
pub(super) const RETRY_MS: i64 = 5_000;

impl Entry {
    pub(super) fn schedule_source(&mut self, ctx: &Transaction<'_>, at: Option<i64>) -> Result<()> {
        let id = self.run.key.run;
        let key = |time: i64| format!("{PREFIX}{time:016x}/{id}");
        if let Some(old) = self.source_wake.take() {
            ctx.delete_document(&key(old))?;
        }
        if let Some(time) = at {
            ctx.put_document(&key(time), &(time, id))?;
        }
        self.source_wake = at;
        Ok(())
    }
}

pub(super) fn next(ctx: &Transaction<'_>) -> Result<Option<(i64, Uuid)>> {
    Ok(ctx
        .documents_after(PREFIX, None, 1)?
        .into_iter()
        .next()
        .map(|(_, value)| value))
}

// Hand off one key per alarm. Keep a durable retry across queue saturation,
// process loss and uncertain Git publication until the deletion is confirmed.
pub(in crate::cells) fn due(ctx: &mut Transaction<'_>) -> Result<Option<Key>> {
    let Some((time, id)) = next(ctx)?.filter(|(at, _)| *at <= ctx.now_ms()) else {
        return Ok(None);
    };
    let mut entry = Lookup::execute(ctx, id)?
        .filter(|row| row.finished() && row.source_wake == Some(time))
        .ok_or(Error::Invalid("Missing Actions source expiry"))?;
    entry.schedule_source(ctx, Some(ctx.now_ms().saturating_add(RETRY_MS)))?;
    ctx.put_document(&index(id), &entry)?;
    schedule(ctx)?;
    Ok(Some(entry.run.key))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    Retained,
    Deleting,
    /// The transaction removed the private ref of the run. A push run has none.
    Expired {
        transaction: Option<String>,
    },
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Expire {
    pub run: Run,
    pub transaction: Option<String>,
}

impl Mutation for Expire {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6106;
    type Input = Self;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, request: Self) -> Result<MutationResult<bool>> {
        let run = request.run;
        let id = run.key.run;
        let mut row = Lookup::execute(ctx, id)?
            .filter(|entry| entry.run == run)
            .ok_or(Error::RequestConflict)?;
        if !row.finished()
            || row.pending
            || !row.permitted.is_empty()
            || !row.executing.is_empty()
            || ctx.now_ms() < run.source_expires_ms
        {
            return Ok(MutationResult::Rejected(false));
        }
        // Rerun admission moves expiry to the latest attempt in this same
        // transaction domain. A stale cleanup cannot claim its shared source.
        match (&row.source, request.transaction) {
            // Its branch reaches the commit of a push run, or a root that it
            // shares with other events does. Only that root needs removal.
            (Source::Retained, None) if run.push.is_some() => {
                row.source = Source::Expired { transaction: None };
                row.schedule_source(ctx, None)?;
                for line in std::mem::take(&mut row.lines) {
                    lines::leave(ctx, line)?;
                }
                schedule(ctx)?;
            }
            (Source::Retained, None) => row.source = Source::Deleting,
            (Source::Deleting, None) | (Source::Expired { .. }, None) => {
                return Ok(MutationResult::Success(true));
            }
            (Source::Deleting, Some(transaction))
                if blake3::Hash::from_hex(&transaction).is_ok() =>
            {
                row.source = Source::Expired {
                    transaction: Some(transaction),
                };
                row.schedule_source(ctx, None)?;
                schedule(ctx)?;
            }
            (Source::Expired { transaction }, Some(id)) if transaction.as_ref() == Some(&id) => {
                return Ok(MutationResult::Success(true));
            }
            _ => return Err(Error::RequestConflict),
        }
        ctx.put_document(&index(id), &row)?;
        super::super::advance_revision(ctx)?;
        Ok(MutationResult::Success(true))
    }
}
