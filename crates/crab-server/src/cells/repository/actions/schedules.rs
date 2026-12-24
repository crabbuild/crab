//! Start workflows at the times that their approvals name.
use super::*;
use crate::actions::plan::Cron;

const KEY: &str = "actions/v1/schedules";
const RETRY_MS: i64 = 30_000;
// As on GitHub, no line starts its workflow more often.
const INTERVAL_MS: i64 = 5 * 60_000;

/// The times of a repository. It arms no alarm while it has none.
#[derive(Deserialize, Serialize)]
struct Timetable {
    repository: Uuid,
    epoch: u32,
    reference: String,
    slots: Vec<Slot>,
}

/// One cron line of a workflow.
#[derive(Deserialize, Serialize)]
struct Slot {
    path: String,
    line: String,
    /// When this slot needs the worker next.
    at: i64,
    /// An event without a run or a refusal, and when the worker first got it.
    event: Option<(Uuid, i64)>,
}

impl Slot {
    // Times that passed meanwhile start no run of their own.
    fn rest(&mut self, now: i64) -> Result<()> {
        let started = self.event.take().map(|(_, at)| at + INTERVAL_MS - 60_000);
        let after = started.map_or(now, |started| now.max(started));
        let next = Cron::parse(&self.line).and_then(|cron| cron.after(after));
        self.at = next.ok_or(Error::Invalid("Invalid Actions schedule"))?;
        Ok(())
    }
}

/// Follows the current approvals. A line that stays keeps its next time.
pub(super) fn approved(ctx: &Transaction<'_>) -> Result<()> {
    let saved = ctx.document::<Timetable>(KEY)?;
    // Without the state of Actions, no run could start.
    let policy = match state(ctx)? {
        Some(_) => pull::policy(ctx)?,
        None => None,
    };
    let now = ctx.now_ms();
    let current = policy.iter().flat_map(|policy| &policy.workflows);
    let current = current.filter(|workflow| workflow.expires_ms > now);
    let lines: BTreeSet<_> = current
        .flat_map(|w| w.schedule.iter().map(|line| (w.path.clone(), line.clone())))
        .collect();
    if saved.is_none() && lines.is_empty() {
        return Ok(());
    }
    let mut saved = saved.map_or_else(Vec::new, |table| table.slots);
    let mut slots = Vec::new();
    for (path, line) in lines {
        let known = saved.iter().position(|s| s.path == path && s.line == line);
        slots.push(match known {
            Some(index) => saved.swap_remove(index),
            None => {
                let mut slot = Slot {
                    path,
                    line,
                    at: now,
                    event: None,
                };
                slot.rest(now)?;
                slot
            }
        });
    }
    match policy.filter(|_| !slots.is_empty()) {
        Some(policy) => ctx.put_document(
            KEY,
            &Timetable {
                repository: policy.repository,
                epoch: policy.epoch,
                reference: policy.reference.clone(),
                slots,
            },
        )?,
        None => {
            ctx.delete_document(KEY)?;
        }
    }
    schedule(ctx)
}

pub(super) fn next(ctx: &Transaction<'_>) -> Result<Option<(i64, Uuid)>> {
    let table = ctx.document::<Timetable>(KEY)?;
    let slots = table.iter().flat_map(|table| &table.slots);
    Ok(slots.map(|slot| (slot.at, Uuid::nil())).min())
}

/// A workflow whose time has come. Its run starts from the tip of the trusted
/// branch.
pub(crate) struct Due {
    pub binding: Binding,
    pub reference: String,
    pub path: String,
    pub line: String,
}

pub(in crate::cells) fn due(ctx: &mut Transaction<'_>) -> Result<Option<push::Work>> {
    let now = ctx.now_ms();
    let Some(mut table) = ctx.document::<Timetable>(KEY)? else {
        return Ok(None);
    };
    let waiting = table.slots.iter_mut().filter(|slot| slot.at <= now);
    let Some(slot) = waiting.min_by_key(|slot| slot.at) else {
        return Ok(None);
    };
    let (submission, first) = *slot.event.get_or_insert_with(|| (Uuid::now_v7(), now));
    // A server without its storage must not collect every missed time.
    let due = if first + QUEUE_MS <= now {
        tracing::warn!(repository = %table.repository, path = %slot.path, line = %slot.line, "no run started for the schedule of a workflow within an hour");
        slot.rest(now)?;
        None
    } else {
        slot.at = now + RETRY_MS;
        Some(push::Work::Schedule(Box::new(Due {
            binding: Binding {
                repository: table.repository,
                owner_epoch: table.epoch,
                actor: IdentityKey {
                    issuer: native::ISSUER.into(),
                    subject: "schedule".into(),
                },
                submission,
                fingerprint: push::digest([&slot.path, &slot.line]),
            },
            reference: table.reference.clone(),
            path: slot.path.clone(),
            line: slot.line.clone(),
        })))
    };
    ctx.put_document(KEY, &table)?;
    schedule(ctx)?;
    Ok(due)
}

/// Ends an event, because a captured request or a refusal takes its place.
pub(super) fn settle(ctx: &Transaction<'_>, event: Uuid) -> Result<bool> {
    let Some(mut table) = ctx.document::<Timetable>(KEY)? else {
        return Ok(false);
    };
    let mut slots = table.slots.iter_mut();
    let Some(slot) = slots.find(|slot| slot.event.is_some_and(|(id, _)| id == event)) else {
        return Ok(false);
    };
    slot.rest(ctx.now_ms())?;
    skips::retract_schedule(ctx, &slot.path)?;
    ctx.put_document(KEY, &table)?;
    schedule(ctx)?;
    Ok(true)
}

/// Whether an approval covers the run that this request asks for.
pub(super) fn approves(ctx: &Transaction<'_>, intent: &Intent, workflow: Uuid) -> Result<bool> {
    let Some(host) = ctx.executor else {
        return Ok(false);
    };
    let now = ctx.now_ms();
    let run = Run {
        enrollment: None,
        key: Key {
            repository: intent.binding.repository,
            run: intent.binding.submission,
            attempt: 1,
        },
        workflow,
        event: intent.binding.submission,
        source_transaction: String::new(),
        push: None,
        pull: None,
        schedule: intent.schedule.clone(),
        full_name: intent.full_name.clone(),
        reference: intent.reference.clone(),
        path: intent.path.clone(),
        commit: intent.commit.clone(),
        owner_epoch: intent.binding.owner_epoch,
        plan_digest: intent.plan.digest()?,
        queued_ms: now,
        source_expires_ms: now,
        queue_deadline_ms: now,
        deadline_ms: now,
    };
    Ok(host.approve(&run, &intent.plan, now).is_some())
}

/// Says why a time started no run.
#[derive(Deserialize, Serialize)]
pub(crate) struct Refuse {
    pub event: Uuid,
    pub commit: String,
    pub reason: skips::Reason,
}

impl Mutation for Refuse {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6130;
    type Input = Self;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<()>> {
        let table = ctx.document::<Timetable>(KEY)?;
        let owns = |slot: &&Slot| slot.event.is_some_and(|(id, _)| id == input.event);
        if let Some(table) = table
            && let Some(slot) = table.slots.iter().find(owns)
            && settle(ctx, input.event)?
        {
            let skip = skips::Skip {
                event: input.event,
                epoch: table.epoch,
                trigger: "schedule".into(),
                reference: table.reference.clone(),
                commit: input.commit,
                pull: None,
                at: ctx.now_ms(),
                reasons: BTreeMap::from([(slot.path.clone(), input.reason)]),
            };
            skip.record(ctx)?;
        }
        // Another worker was faster, or an earlier reply was lost.
        Ok(MutationResult::Success(()))
    }
}
