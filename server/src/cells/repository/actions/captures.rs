//! Settle manual and scheduled captures that lost their publication or its confirmation.
use super::*;
use crate::cells::repository::git_publication;

const WAKE: &str = "actions/v1/capture-wake/";
const FIRST_MS: i64 = 60_000;
const LAST_MS: i64 = 3_600_000;

fn key(id: Uuid) -> String {
    format!("actions/v1/captures/{id}")
}

fn wake(at: i64, id: Uuid) -> String {
    format!("{WAKE}{at:016x}/{id}")
}

#[derive(Deserialize, Serialize)]
pub(super) struct Reservation {
    pub intent: Intent,
    pub workflow: Uuid,
    pub requested_ms: i64,
    at: i64,
}

impl Reservation {
    pub(super) fn load(ctx: &Transaction<'_>, id: Uuid) -> Result<Option<Self>> {
        ctx.document(&key(id))
    }

    pub(super) fn create(ctx: &Transaction<'_>, intent: Intent, workflow: Uuid) -> Result<()> {
        let requested_ms = ctx.now_ms();
        let mut saved = Self {
            intent,
            workflow,
            requested_ms,
            at: requested_ms,
        };
        saved.arm(ctx)
    }

    // The first check leaves a live request time to answer. Each later one
    // waits as long as the request has already waited.
    fn arm(&mut self, ctx: &Transaction<'_>) -> Result<()> {
        let first = FIRST_MS;
        #[cfg(test)]
        let first = if self.intent.short_source {
            1000
        } else {
            first
        };
        let id = self.intent.binding.submission;
        let now = ctx.now_ms();
        ctx.delete_document(&wake(self.at, id))?;
        self.at = now + (now - self.requested_ms).clamp(first, LAST_MS);
        ctx.put_document(&wake(self.at, id), &(self.at, id))?;
        ctx.put_document(&key(id), self)?;
        schedule(ctx)
    }

    fn remove(&self, ctx: &Transaction<'_>) -> Result<()> {
        let id = self.intent.binding.submission;
        ctx.delete_document(&wake(self.at, id))?;
        ctx.delete_document(&key(id))?;
        schedule(ctx)
    }

    pub(super) fn admit(
        self,
        ctx: &mut Transaction<'_>,
        transaction: String,
        queued_ms: i64,
    ) -> Result<MutationResult<Decision>> {
        self.remove(ctx)?;
        let trigger = Trigger::Manual {
            queued_ms,
            schedule: self.intent.schedule,
            #[cfg(test)]
            short_queue: self.intent.short_queue,
            #[cfg(test)]
            short_source: self.intent.short_source,
        };
        let Intent {
            binding,
            commit,
            revision,
            reference,
            path,
            plan,
            full_name,
            ..
        } = self.intent;
        let line = lines::keep(ctx, lines::Root::source(&binding, &commit), &transaction)?;
        let decision = Admit {
            binding,
            commit,
            transaction,
        }
        .enqueue(
            ctx,
            self.workflow,
            reference,
            path,
            crate::actions::Planned {
                plan,
                revision,
                full_name,
            },
            trigger,
            &[line],
        )?;
        lines::leave(ctx, line)?;
        Ok(decision)
    }
}

pub(super) fn next(ctx: &Transaction<'_>) -> Result<Option<(i64, Uuid)>> {
    Ok(ctx
        .documents_after(WAKE, None, 1)?
        .into_iter()
        .next()
        .map(|(_, value)| value))
}

/// Pretend that a request has waited this long and is due for a check.
#[cfg(test)]
pub(super) fn age(ctx: &Transaction<'_>, id: Uuid, ms: i64) -> Result<()> {
    let mut saved = Reservation::load(ctx, id)?.unwrap();
    ctx.delete_document(&wake(saved.at, id))?;
    saved.requested_ms -= ms;
    saved.at = ctx.now_ms();
    ctx.put_document(&wake(saved.at, id), &(saved.at, id))?;
    ctx.put_document(&key(id), &saved)
}

pub(crate) struct Unconfirmed {
    pub binding: Binding,
    pub commit: String,
    /// The run could no longer start, so admitting it only ends it.
    pub expired: bool,
    /// Its approval asks for this run, and no person does.
    pub scheduled: bool,
}

pub(in crate::cells) fn due(ctx: &mut Transaction<'_>) -> Result<Option<push::Work>> {
    let Some((at, id)) = next(ctx)?.filter(|(at, _)| *at <= ctx.now_ms()) else {
        return Ok(None);
    };
    let mut saved = Reservation::load(ctx, id)?
        .filter(|saved| saved.at == at)
        .ok_or(Error::RequestConflict)?;
    saved.arm(ctx)?;
    Ok(Some(push::Work::Capture(Box::new(Unconfirmed {
        expired: saved.requested_ms + QUEUE_MS <= ctx.now_ms(),
        scheduled: saved.intent.schedule.is_some(),
        binding: saved.intent.binding,
        commit: saved.intent.commit,
    }))))
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Settle {
    pub binding: Binding,
    /// Absent only while the caller's plan lease proves that nothing published.
    pub transaction: Option<String>,
}

impl Mutation for Settle {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6124;
    type Input = Self;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<bool>> {
        let Some(saved) = Reservation::load(ctx, input.binding.submission)?
            .filter(|saved| saved.intent.binding == input.binding)
        else {
            // The requester settled it first, or an earlier reply was lost.
            return Ok(MutationResult::Success(true));
        };
        let Some(transaction) = input.transaction else {
            // An accepted decision can still publish these refs.
            if git_publication::Get::execute(ctx, ())?.is_some() {
                return Ok(MutationResult::Rejected(false));
            }
            saved.remove(ctx)?;
            give_back(ctx, 1)?;
            super::super::advance_revision(ctx)?;
            return Ok(MutationResult::Success(true));
        };
        if blake3::Hash::from_hex(&transaction).is_err() {
            return Err(Error::RequestConflict);
        }
        // Keep the time of the request. A late start must neither outlive its
        // queue deadline nor replace a run that was requested after it.
        let queued_ms = saved.requested_ms;
        Ok(match saved.admit(ctx, transaction, queued_ms)? {
            MutationResult::Success(Decision::Accepted(_)) => MutationResult::Success(true),
            _ => MutationResult::Rejected(false),
        })
    }
}
