//! A rerun advances one logical run and reuses its original source.
use super::*;

fn archive(key: Key) -> String {
    format!("actions/v1/attempts/{}/{}", key.run, key.attempt)
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Attempt {
    pub id: Uuid,
    pub attempt: Option<u32>,
}

impl Read for Attempt {
    const RETRY_UNAVAILABLE: bool = true;
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6117;
    type Input = Self;
    type Output = Option<Entry>;

    fn execute(ctx: &mut Transaction<'_>, request: Self) -> Result<Self::Output> {
        let Some(current) = Lookup::execute(ctx, request.id)? else {
            return Ok(None);
        };
        let Some(attempt) = request.attempt.filter(|&n| n != current.run.key.attempt) else {
            return Ok(Some(current));
        };
        if attempt == 0 || attempt > current.run.key.attempt {
            return Ok(None);
        }
        let key = Key {
            attempt,
            ..current.run.key
        };
        let mut prior = ctx
            .document::<Entry>(&archive(key))?
            .filter(|row| {
                row.run.key == key && row.run.event == current.run.event && row.finished()
            })
            .ok_or(Error::RequestConflict)?;
        // Only the current row owns expiry of the common source.
        prior.source = current.source;
        Ok(Some(prior))
    }
}

// An event's run reports through a check that newer runs share. Repeat it only
// while it still owns that check, so an old result cannot replace a newer one.
fn selected(ctx: &Transaction<'_>, entry: &Entry) -> Result<bool> {
    let run = &entry.run;
    let Some(check) = entry.check else {
        return Ok(!run.automatic());
    };
    if native::owned(ctx, run, check)?.is_none() {
        return Ok(false);
    }
    match &run.pull {
        Some(origin) => Ok(pull::subject(ctx, origin, run.event)?.is_some()),
        None => Ok(true),
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Rerun {
    pub binding: Binding,
    pub previous: Key,
    pub plan: crate::actions::plan::Plan,
    pub replay: Replay,
}

impl Mutation for Rerun {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6117;
    type Input = Self;
    type Output = Decision;

    fn execute(ctx: &mut Transaction<'_>, request: Self) -> Result<MutationResult<Decision>> {
        let Self {
            binding,
            previous,
            plan,
            replay,
        } = request;
        if let Some(decision) = Submission::execute(ctx, binding.clone())? {
            return Ok(MutationResult::Success(decision));
        }
        let conflict = || Ok(MutationResult::Rejected(Decision::Conflict));
        let Some(mut prior) = Lookup::execute(ctx, previous.run)? else {
            return conflict();
        };
        let mut run = prior.run.clone();
        let now = ctx.now_ms();
        if run.key != previous
            || run.key.repository != binding.repository
            || run.owner_epoch != binding.owner_epoch
            || !prior.finished()
            || prior.pending
            // Its last update still has a wake. The new attempt has no update
            // to deliver then, which would fail every repository alarm.
            || prior.update.is_some()
            || !prior.executing.is_empty()
            || !prior.permitted.is_empty()
            || !prior.leases.is_empty()
            || !prior.groups.is_empty()
            || !matches!(prior.source, retention::Source::Retained)
            || run.source_expires_ms <= now
            || !plan.matches_catalog()
            || plan.digest()? != run.plan_digest
            || !selected(ctx, &prior)?
        {
            return conflict();
        }
        let mut ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
        if ledger.registry.as_ref().is_none_or(|registry| {
            registry.epoch != run.owner_epoch
                || registry.workflows.get(&run.path) != Some(&run.workflow)
        }) {
            return conflict();
        }
        if ledger.queued >= MAX_QUEUED {
            return Ok(MutationResult::Rejected(Decision::Full));
        }
        run.key.attempt = previous
            .attempt
            .checked_add(1)
            .ok_or(Error::RequestConflict)?;
        run.queued_ms = now;
        run.queue_deadline_ms = now + QUEUE_MS;
        run.deadline_ms = now + RUN_MS;
        // An unapproved dispatch stays planning-only. Never switch a retained
        // plan to a different signed executor, catalog or runner image.
        if run.enrollment.is_some() {
            let Some(host) = ctx.executor.filter(|h| h.authorizes(&run, now)) else {
                return conflict();
            };
            if !plan.supports_executor() {
                return conflict();
            }
            run.queue_deadline_ms = run.queue_deadline_ms.min(host.expires_ms());
        }
        // Expire and this transition compete for the same terminal row.
        // The new attempt re-arms the original deadline only after retirement.
        prior.schedule_source(ctx, None)?;
        let lines = std::mem::take(&mut prior.lines);
        ctx.put_document(&archive(previous), &prior)?;
        ledger.queued += 1;
        ctx.put_document(STATE, &ledger)?;
        let decision = Admit::queue(ctx, binding, run, plan, prior.revision, replay, lines)?;
        if let MutationResult::Success(Decision::Accepted(run)) = &decision
            && run.automatic()
        {
            // The merge gate and queue cancellation find a run by its event.
            // Keep the event's own binding and select the attempt it now names.
            let key = automatic_receipt(run.event);
            let mut saved = ctx.document::<Saved>(&key)?.ok_or(Error::RequestConflict)?;
            saved.run = (**run).clone();
            ctx.put_document(&key, &saved)?;
        }
        Ok(decision)
    }
}
