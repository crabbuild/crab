//! The first member of a concurrency group holds it. The newest other waits.
use super::*;

type Member = (Uuid, Option<usize>);

#[derive(Deserialize, Serialize)]
pub(super) struct Claim {
    slot: String,
    job: Option<usize>,
    behind: Option<Uuid>,
}

impl Entry {
    // The run whose work still holds the group of this run or of its job.
    pub(crate) fn behind(&self, job: Option<usize>) -> Option<Uuid> {
        self.groups.iter().find(|claim| claim.job == job)?.behind
    }

    // A job waiting for its group is ready but must not take capacity.
    pub(super) fn grantable(&self) -> Option<usize> {
        self.waiting
            .iter()
            .copied()
            .find(|job| !self.unclaimed.contains_key(job) && self.behind(Some(*job)).is_none())
    }

    // Planning-only runs never start, and a replaced approval cannot start
    // the rest.
    fn startable(&self, ctx: &Transaction<'_>) -> bool {
        ctx.executor
            .is_some_and(|host| host.authorizes(&self.run, ctx.now_ms()))
    }

    // Such a run must not hold a group until its queue deadline.
    fn stalled(&self, ctx: &Transaction<'_>) -> bool {
        self.executing.is_empty() && !self.startable(ctx)
    }

    // Work that was cancelled, or a job with only its sandbox left to retire.
    fn ending(&self, job: Option<usize>) -> bool {
        self.stop.is_some()
            || job.is_some_and(|i| {
                !self.pending && !self.permitted.contains(&i) && !self.waiting.contains(&i)
            })
    }

    // Jobs of one run can share a group. Its stored row is older than the
    // one in hand, so changing the stored row would lose the update.
    fn member(
        &mut self,
        ctx: &Transaction<'_>,
        run: Uuid,
        change: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        if run == self.run.key.run {
            return change(self);
        }
        let mut other = ctx
            .document::<Self>(&index(run))?
            .ok_or(Error::Invalid("Missing group member"))?;
        change(&mut other)?;
        ctx.put_document(&index(run), &other)
    }

    pub(super) fn claim(
        &mut self,
        ctx: &Transaction<'_>,
        policy: &Concurrency,
        job: Option<usize>,
    ) -> Result<()> {
        let id = self.run.key.run;
        let digest = blake3::hash(policy.group.as_bytes());
        let slot = format!("actions/v1/groups/{}/{digest}", self.run.owner_epoch);
        let mut members = ctx.document::<Vec<Member>>(&slot)?.unwrap_or_default();
        // Work that cannot start ends here. It would only stop work that can.
        // So does a run admitted after a newer event, because its planning or
        // recovery took longer. A job that waited for other jobs joins when it
        // is ready, so the age of its run no longer decides.
        let admitting = self.pending;
        let rank = |entry: &Self| {
            let queued = admitting.then_some(entry.run.queued_ms);
            (entry.startable(ctx), queued)
        };
        for &(run, member) in members.iter().filter(|(run, _)| *run != id) {
            let other = ctx
                .document::<Self>(&index(run))?
                .ok_or(Error::Invalid("Missing group member"))?;
            if !other.ending(member) && rank(&other) > rank(self) {
                return self.displace(ctx, job, run);
            }
        }
        if members.len() > 1
            && let Some((run, older)) = members.pop()
        {
            self.member(ctx, run, |entry| {
                entry.groups.retain(|claim| claim.job != older);
                entry.displace(ctx, older, id)
            })?;
        }
        let holder = members.first().copied();
        if let Some((run, older)) = holder {
            self.member(ctx, run, |entry| {
                if policy.cancel_in_progress || entry.stalled(ctx) {
                    entry.displace(ctx, older, id)?;
                }
                Ok(())
            })?;
        }
        members.push((id, job));
        ctx.put_document(&slot, &members)?;
        self.groups.push(Claim {
            slot,
            job,
            behind: holder.map(|(run, _)| run),
        });
        Ok(())
    }

    fn displace(&mut self, ctx: &Transaction<'_>, job: Option<usize>, by: Uuid) -> Result<()> {
        if self.finished() {
            return Err(Error::Invalid("Terminal group member"));
        }
        // ActionRun refuses a second result for a job that has ended.
        if self.ending(job) {
            return Ok(());
        }
        match job {
            Some(i) => self.observe(ctx, i, Change::Replaced(by)),
            None => self.stop(ctx, Stop::Replacement(by)),
        }
    }

    // Leave the groups of ended work and return the runs that move up.
    // A cancelled job can still act until its sandbox is gone.
    pub(super) fn leave(&mut self, ctx: &Transaction<'_>) -> Result<BTreeSet<Uuid>> {
        let id = self.run.key.run;
        let (kept, ended): (Vec<_>, Vec<_>) = std::mem::take(&mut self.groups)
            .into_iter()
            .partition(|claim| match &claim.job {
                None => !self.finished(),
                Some(i) => [&self.waiting, &self.permitted, &self.executing]
                    .iter()
                    .any(|jobs| jobs.contains(i)),
            });
        self.groups = kept;
        let mut promoted = BTreeSet::new();
        for Claim { slot, job, .. } in ended {
            let mut members = ctx.document::<Vec<Member>>(&slot)?.unwrap_or_default();
            let at = members
                .iter()
                .position(|member| *member == (id, job))
                .ok_or(Error::Invalid("Group membership changed"))?;
            members.remove(at);
            let Some(&(run, job)) = members.first() else {
                ctx.delete_document(&slot)?;
                continue;
            };
            ctx.put_document(&slot, &members)?;
            if at > 0 {
                continue;
            }
            self.member(ctx, run, |entry| {
                if let Some(claim) = entry.groups.iter_mut().find(|claim| claim.job == job) {
                    claim.behind = None;
                }
                Ok(())
            })?;
            if run != id {
                promoted.insert(run);
            }
        }
        Ok(promoted)
    }
}
