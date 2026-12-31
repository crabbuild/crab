//! A lease fences result delivery. It never proves that a child has stopped.
use super::*;
use crate::actions::plan::{MAX_STEPS, Outcome};
use ed25519_dalek::{Signature, VerifyingKey};
use permits::{Assignment, Evidence, ExecutorPermit};

const PREFIX: &str = "actions/v1/leases/";
pub(in crate::cells) const LEASE_MS: i64 = 60_000;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(in crate::cells) struct Lease {
    pub(in crate::cells) until: i64,
    pub(in crate::cells) deadline: i64,
    pub(in crate::cells) sequence: u64,
}

impl Lease {
    pub(super) fn live(&self, now: i64) -> bool {
        now < self.until
    }
}

fn wake(id: Uuid, job: usize, at: i64) -> String {
    format!("{PREFIX}{at:016x}/{id}/{job:02}")
}

impl Entry {
    pub(super) fn clear_lease(&mut self, ctx: &Transaction<'_>, job: usize) -> Result<()> {
        if let Some(lease) = self.leases.remove(&job) {
            ctx.delete_document(&wake(self.run.key.run, job, lease.until))?;
        }
        Ok(())
    }

    pub(super) fn renew(
        &mut self,
        ctx: &Transaction<'_>,
        job: usize,
        sequence: u64,
        valid_until_ms: i64,
    ) -> Result<i64> {
        let minutes = *self.timeouts.get(job).ok_or(Error::RequestConflict)?;
        let deadline = self.leases.get(&job).map_or_else(
            || (ctx.now_ms() + minutes as i64 * 60_000).min(self.run.deadline_ms),
            |lease| lease.deadline,
        );
        self.clear_lease(ctx, job)?;
        // A delayed heartbeat cannot keep a lost executor alive beyond the
        // deadline it signed, or extend the original job timeout.
        let until = deadline.min(ctx.now_ms() + LEASE_MS).min(valid_until_ms);
        let id = self.run.key.run;
        ctx.put_document(&wake(id, job, until), &(until, id, job))?;
        self.leases.insert(
            job,
            Lease {
                until,
                deadline,
                sequence,
            },
        );
        Ok(until)
    }

    pub(super) fn observe(
        &mut self,
        ctx: &Transaction<'_>,
        job: usize,
        change: Change,
    ) -> Result<()> {
        self.clear_lease(ctx, job)?;
        if self.stop.is_some() {
            return Ok(());
        }
        self.arm_update(ctx)?;
        let Scope::Jobs(batch) = self
            .update
            .get_or_insert_with(|| Scope::Jobs(BTreeMap::new()))
        else {
            return Err(Error::Invalid("Invalid Actions update"));
        };
        // A group replacement arriving before acknowledgement cannot
        // overwrite an accepted completion, including on a merged retry.
        batch.entry(job).or_insert(change);
        Ok(())
    }

    /// Ends a job that gets no result, because its lease ended or its sandbox
    /// is gone.
    pub(super) fn lose(&mut self, ctx: &Transaction<'_>, job: usize) -> Result<()> {
        let lease = self.leases.get(&job).ok_or(Error::RequestConflict)?;
        let at = lease.until.min(ctx.now_ms());
        let lost = at < lease.deadline;
        self.observe(ctx, job, Change::Expired { at, lost })
    }
}

fn first(ctx: &Transaction<'_>) -> Result<Option<(i64, Uuid, usize)>> {
    Ok(ctx
        .documents_after(PREFIX, None, 1)?
        .into_iter()
        .next()
        .map(|(_, v)| v))
}

pub(super) fn next(ctx: &Transaction<'_>) -> Result<Option<(i64, Uuid)>> {
    Ok(first(ctx)?.map(|(at, id, _)| (at, id)))
}

pub(super) fn expire(ctx: &Transaction<'_>) -> Result<()> {
    if let Some((at, id, job)) = first(ctx)?.filter(|(at, _, _)| *at <= ctx.now_ms()) {
        let mut row = ctx
            .document::<Entry>(&index(id))?
            .ok_or(Error::NotInitialized)?;
        if row.leases.get(&job).is_none_or(|l| l.until != at) {
            return Err(Error::Invalid("Invalid Actions lease wake"));
        }
        let ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
        if row.revoked(ctx, ledger.epoch()) {
            row.stop(ctx, Stop::Writer)?;
        } else {
            row.lose(ctx, job)?;
        }
        ctx.put_document(&index(id), &row)?;
        super::super::advance_revision(ctx)?;
        schedule(ctx)?;
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Report {
    pub assignment: Assignment,
    pub sequence: u64,
    pub valid_until_ms: i64,
    pub result: Option<Outcome>,
    pub caches: Vec<Uuid>,
    pub signature: Vec<u8>,
}

impl Report {
    // Include the evidence for the whole child, not just its reusable
    // name. The verifier always takes its public key from the original grant.
    pub(in crate::cells) fn message(&self, permit: &ExecutorPermit) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "crab/actions/result/v1",
            permit,
            self.sequence,
            self.valid_until_ms,
            &self.result,
            &self.caches,
        ))?)
    }
}

impl Mutation for Report {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6108;
    type Input = Self;
    type Output = Option<i64>;

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<Self::Output>> {
        use cellule::sdk::containers::SandboxAllocationState;
        let id = input.assignment.run.key.run;
        let job = input.assignment.job;
        let permit = ctx
            .document::<ExecutorPermit>(&permits::receipt_key(input.assignment.run.key, job))?
            .ok_or(Error::RequestConflict)?;
        let ready = matches!(&permit.evidence,
            Evidence::Catalog(child) if child.state == SandboxAllocationState::Ready);
        // Without a ready sandbox the host can only say that the job failed.
        let failed = input.result.as_ref().is_some_and(|result| result.failed);
        if permit.assignment != input.assignment || !(ready || failed) {
            return Err(Error::RequestConflict);
        }
        let mut row = Lookup::execute(ctx, id)?
            .filter(|row| row.run == input.assignment.run)
            .ok_or(Error::RequestConflict)?;
        let lease = row.leases.get(&job).ok_or(Error::RequestConflict)?;
        if row.run.enrollment.is_some()
            && ctx.executor.is_none_or(|e| {
                !e.authorizes(&row.run, ctx.now_ms()) || e.executor() != input.assignment.executor
            })
        {
            return Err(Error::RequestConflict);
        }
        if !queue::authorized(ctx, &row.run)?
            || row.finished()
            || row.stop.is_some()
            || !row.executing.contains(&job)
            || !row.permitted.contains(&job)
            || !(ctx.now_ms() + 1..=row.run.deadline_ms).contains(&input.valid_until_ms)
            || !lease.live(ctx.now_ms())
            || (input.result.is_none() && input.valid_until_ms <= lease.until)
            || lease.sequence.checked_add(1) != Some(input.sequence)
            || state(ctx)?.is_none_or(|s| s.epoch() != row.run.owner_epoch)
            || serde_json::to_vec(&input.result)?.len() > Outcome::BYTES
        {
            return Err(Error::RequestConflict);
        }
        let key = blake3::Hash::from_hex(&permit.assignment.executor)
            .map_err(|_| Error::RequestConflict)?;
        let key = VerifyingKey::from_bytes(key.as_bytes()).map_err(|_| Error::RequestConflict)?;
        let signature =
            Signature::from_slice(&input.signature).map_err(|_| Error::RequestConflict)?;
        key.verify_strict(&input.message(&permit)?, &signature)
            .map_err(|_| Error::RequestConflict)?;
        if !input.caches.is_empty() {
            let failed = input.result.as_ref().is_none_or(|result| result.failed);
            if failed || input.caches.len() > MAX_STEPS {
                return Err(Error::RequestConflict);
            }
            cache::publish(ctx, row.run.key, job, &input.caches)?;
        }
        let until = if let Some(result) = input.result {
            row.observe(ctx, job, Change::Completed(result))?;
            None
        } else {
            Some(row.renew(ctx, job, input.sequence, input.valid_until_ms)?)
        };
        ctx.put_document(&index(id), &row)?;
        super::super::advance_revision(ctx)?;
        schedule(ctx)?;
        Ok(MutationResult::Success(until))
    }
}
