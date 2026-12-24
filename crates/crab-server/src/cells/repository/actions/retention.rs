//! Give up the commits of a terminal run.
use super::*;

const PREFIX: &str = "actions/v1/expiry/";

impl Entry {
    /// Whether the run still keeps its commits. It cannot run again without.
    pub(crate) fn retained(&self) -> bool {
        !self.lines.is_empty()
    }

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

/// Ends the retention of one run per alarm. A rerun takes the lines over in a
/// transaction of its own, so it and an expiry can never both have them.
pub(super) fn expire(ctx: &Transaction<'_>) -> Result<()> {
    let Some((at, id)) = next(ctx)?.filter(|(at, _)| *at <= ctx.now_ms()) else {
        return Ok(());
    };
    let mut entry = ctx
        .document::<Entry>(&index(id))?
        .filter(|row| row.finished() && row.source_wake == Some(at))
        .ok_or(Error::Invalid("Missing Actions source expiry"))?;
    entry.schedule_source(ctx, None)?;
    for line in std::mem::take(&mut entry.lines) {
        lines::leave(ctx, line)?;
    }
    ctx.put_document(&index(id), &entry)?;
    super::super::advance_revision(ctx)?;
    schedule(ctx)
}
