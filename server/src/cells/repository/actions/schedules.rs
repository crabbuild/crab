//! Start workflows at the times that their approvals name.
use super::*;
use crab_server_actions_plan::cron::Cron;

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
    // Store a path once for all its lines to fit the Cell document budget.
    slots: BTreeMap<String, BTreeMap<String, Slot>>,
}

/// One cron line of a workflow.
#[derive(Clone, Copy, Deserialize, Serialize)]
struct Slot {
    /// When this slot needs the worker next.
    at: i64,
    /// An event without a run or a refusal, and when the worker first got it.
    event: Option<(Uuid, i64)>,
}

impl Slot {
    // Times that passed meanwhile start no run of their own.
    fn rest(&mut self, line: &str, now: i64) -> Result<()> {
        let started = self.event.take().map(|(_, at)| at + INTERVAL_MS - 60_000);
        let after = started.map_or(now, |started| now.max(started));
        let next = Cron::parse(line).and_then(|cron| cron.after(after));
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
    let mut slots = BTreeMap::<String, BTreeMap<String, Slot>>::new();
    if let Some(policy) = &policy {
        // A missed alarm belongs to one owner and branch, even if the new
        // approval happens to name the same file and time.
        let old = saved
            .as_ref()
            .filter(|table| table.epoch == policy.epoch && table.reference == policy.reference);
        for workflow in policy.workflows.iter().filter(|w| w.expires_ms > now) {
            for line in &workflow.schedule {
                let path = &workflow.path;
                let known = old.and_then(|t| t.slots.get(path)?.get(line));
                let slot = match known {
                    Some(slot) => *slot,
                    None => {
                        let mut slot = Slot {
                            at: now,
                            event: None,
                        };
                        slot.rest(line, now)?;
                        slot
                    }
                };
                slots
                    .entry(path.clone())
                    .or_default()
                    .insert(line.clone(), slot);
            }
        }
    }
    if let Some(policy) = policy.filter(|_| !slots.is_empty()) {
        ctx.put_document(
            KEY,
            &Timetable {
                repository: policy.repository,
                epoch: policy.epoch,
                reference: policy.reference.clone(),
                slots,
            },
        )?;
    } else if saved.is_some() {
        ctx.delete_document(KEY)?;
    } else {
        return Ok(());
    }
    schedule(ctx)
}

pub(super) fn next(ctx: &Transaction<'_>) -> Result<Option<i64>> {
    let table = ctx.document::<Timetable>(KEY)?;
    let groups = table.iter().flat_map(|table| table.slots.values());
    Ok(groups
        .flat_map(|group| group.values())
        .map(|slot| slot.at)
        .min())
}

impl Timetable {
    fn entries(&mut self) -> impl Iterator<Item = (&String, &String, &mut Slot)> {
        self.slots
            .iter_mut()
            .flat_map(|(path, group)| group.iter_mut().map(move |(line, slot)| (path, line, slot)))
    }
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
    let (repository, epoch, reference) = (table.repository, table.epoch, table.reference.clone());
    let waiting = table.entries().filter(|(_, _, slot)| slot.at <= now);
    let Some((path, line, slot)) = waiting.min_by_key(|(_, _, slot)| slot.at) else {
        return Ok(None);
    };
    // A restart can miss the removal of an approval. Retire stale alarms
    // before asking the worker to read the repository again.
    let active = pull::policy(ctx)?.is_some_and(|policy| {
        policy.epoch == epoch
            && policy.reference == reference
            && policy
                .workflows
                .iter()
                .any(|w| w.expires_ms > now && w.path == *path && w.schedule.contains(line))
    });
    if !active {
        approved(ctx)?;
        return Ok(None);
    }
    let (submission, first) = *slot.event.get_or_insert_with(|| (Uuid::now_v7(), now));
    // A server without its storage must not collect every missed time.
    let due = if first + QUEUE_MS <= now {
        tracing::warn!(%repository, %path, %line, "no run started for the schedule of a workflow within an hour");
        slot.rest(line, now)?;
        None
    } else {
        slot.at = now + RETRY_MS;
        Some(push::Work::Schedule(Box::new(Due {
            binding: Binding {
                repository,
                owner_epoch: epoch,
                actor: IdentityKey {
                    issuer: native::ISSUER.into(),
                    subject: "schedule".into(),
                },
                submission,
                fingerprint: push::digest([path, line]),
            },
            reference,
            path: path.clone(),
            line: line.clone(),
        })))
    };
    ctx.put_document(KEY, &table)?;
    schedule(ctx)?;
    Ok(due)
}

/// Ends an event, because a captured request or a refusal takes its place.
pub(super) fn settle(ctx: &Transaction<'_>, event: Uuid, refusal: Option<Refuse>) -> Result<bool> {
    let Some(mut table) = ctx.document::<Timetable>(KEY)? else {
        return Ok(false);
    };
    let owns = |slot: &Slot| slot.event.is_some_and(|(id, _)| id == event);
    let Some((path, line, slot)) = table.entries().find(|(_, _, slot)| owns(slot)) else {
        return Ok(false);
    };
    slot.rest(line, ctx.now_ms())?;
    if let Some(input) = refusal {
        let reasons = BTreeMap::from([(path.clone(), input.reason)]);
        skips::Skip {
            event,
            epoch: table.epoch,
            trigger: "schedule".into(),
            reference: table.reference.clone(),
            commit: input.commit,
            pull: None,
            at: ctx.now_ms(),
            reasons,
        }
        .record(ctx)?;
    } else {
        skips::retract_schedule(ctx, path)?;
    }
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
        // A late refusal cannot replace a captured run or a later event.
        settle(ctx, input.event, Some(input))?;
        Ok(MutationResult::Success(()))
    }
}
