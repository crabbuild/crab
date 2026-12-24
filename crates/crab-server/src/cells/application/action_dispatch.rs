//! Drive a single already-granted job from the owning ActionRun alarm.
use super::*;
use crate::actions::plan::{Observation, Outcome};
use crate::cells::{
    action_logs::{self, Record},
    enrollment::Enrollment,
    executor::{self, End},
    repository::actions::{
        permits::{Assignment, Authority, Evidence, ExecutorPermit, Receipt},
        reports::{LEASE_MS, Lease, Report},
    },
    unix_now_ms,
};
use cellar::sdk::containers::{SandboxAllocationState, SandboxFailure, SandboxFailureKind};
use ed25519_dalek::Signer;
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::io::AsyncReadExt;

// The runner itself looks for its next step ten times per second.
const FIRST_PAUSE: Duration = Duration::from_millis(100);
// Two alarms and one report fit in the last part of a lease.
const LAST_MS: i64 = 10_000;

pub(super) async fn authority(
    context: &Context,
    assignment: &Assignment,
) -> Result<Option<(Evidence, Lease)>> {
    let request = Request {
        target: Address::Repository(assignment.run.key.repository),
        operation: Authority::ID,
        mutation: None,
        minimum: None,
        input: serde_json::to_value(assignment)?,
    };
    Ok(serde_json::from_value(
        fetch_cell(context, request).await?.output,
    )?)
}

pub(super) async fn report(
    context: &Context,
    host: &Enrollment,
    permit: &ExecutorPermit,
    lease: Lease,
    result: Option<Outcome>,
    caches: Vec<Uuid>,
) -> Result<Option<i64>> {
    let mut report = Report {
        assignment: permit.assignment.clone(),
        sequence: lease
            .sequence
            .checked_add(1)
            .ok_or(Error::RequestConflict)?,
        valid_until_ms: if result.is_some() {
            lease.until
        } else {
            lease.deadline.min(unix_now_ms()?.saturating_add(LEASE_MS))
        },
        result,
        caches,
        signature: Vec::new(),
    };
    report.signature = host.key.sign(&report.message(permit)?).to_bytes().to_vec();
    let target = Address::Repository(permit.assignment.run.key.repository);
    command_from_alarm::<Report>(context, target, report).await
}

pub(super) async fn deliver_lease(
    context: &Context,
    host: &Enrollment,
    child: &cellar::sdk::containers::SandboxAllocation,
    until: i64,
) -> Result<()> {
    // Only a committed expiry can cross the sandbox boundary. Bind the
    // signature to this allocation so another job cannot extend the clock.
    let message = format!("crab/actions/lease/v1/{}/{until}", child.execution_scope);
    let signature = host.key.sign(message.as_bytes()).to_bytes().to_vec();
    let ticket = serde_json::to_vec(&(until, signature))?;
    executor::publish(context, child, "lease", &ticket)
        .await
        .map_err(Error::sdk)?;
    Ok(())
}

// Recover the Repository sequence even if the heartbeat reply was lost.
// Keep the delivery receipt separate from the immutable frame ack digest.
async fn heartbeat(
    context: &Context,
    host: &Enrollment,
    permit: &ExecutorPermit,
    lease: Lease,
) -> Result<bool> {
    let Evidence::Catalog(child) = &permit.evidence else {
        return Err(Error::RequestConflict);
    };
    let storage = context.storage().map_err(Error::sdk)?;
    let key = format!("actions/v1/renewal/{}", child.execution_scope);
    let delivered = storage.get_json(&key).map_err(Error::sdk)?;
    let until = if lease.sequence > 0 && delivered != Some(Value::from(lease.until)) {
        lease.until
    } else {
        if lease.until >= lease.deadline || lease.until > unix_now_ms()? + LEASE_MS / 2 {
            return Ok(false);
        }
        // Submit intent alone is ambiguous. Never keep a missing, cancelled
        // or terminated execution alive just because the alarm still runs.
        let input = executor::execution(&permit.assignment.manifest);
        let status = cellar::sdk::containers::SandboxCatalog::open(context)
            .map_err(Error::sdk)?
            .execute_child(context, child, "container.execution.observe", input)
            .await
            .map_err(Error::sdk)?;
        if status["state"] != "running" || status["cancel_requested"] != false {
            return Ok(false);
        }
        report(context, host, permit, lease, None, Vec::new())
            .await?
            .ok_or(Error::RequestConflict)?
    };
    deliver_lease(context, host, child, until).await?;
    storage
        .put_json(&key, &Value::from(until))
        .map_err(Error::sdk)?;
    storage.sync().await.map_err(Error::sdk)?;
    Ok(true)
}

async fn stage_checkout(
    context: &Context,
    host: &Enrollment,
    permit: &ExecutorPermit,
    mut lease: Lease,
    pack: crab_remote_git::GeneratedPack,
) -> Result<(Value, Lease)> {
    let Evidence::Catalog(child) = &permit.evidence else {
        return Err(Error::RequestConflict);
    };
    let assignment = &permit.assignment;
    let mut file = tokio::fs::File::open(pack.path())
        .await
        .map_err(Error::sdk)?;
    let mut buffer = vec![0; executor::PACK_CHUNK_BYTES];
    let mut digest = Sha256::new();
    let mut remaining = pack.size();
    let mut chunks = 0_usize;
    while remaining > 0 {
        // Bound unobserved revocation to eight writes. Until submit, the
        // trusted writer can replace a numbered slot after an uncertain reply.
        if chunks.is_multiple_of(8)
            && authority(context, assignment).await? != Some((permit.evidence.clone(), lease))
        {
            return Err(Error::RequestConflict);
        }
        let size = remaining.min(buffer.len() as u64) as usize;
        let bytes = &mut buffer[..size];
        file.read_exact(bytes).await.map_err(Error::sdk)?;
        if lease.until <= unix_now_ms()? {
            return Err(Error::RequestConflict);
        }
        executor::publish(context, child, &format!("pack-{chunks}"), bytes)
            .await
            .map_err(Error::sdk)?;
        digest.update(bytes);
        remaining -= size as u64;
        chunks += 1;
        // Renew only after a confirmed write. The durable sequence limits
        // retries across owner loss. No workload can run until the host arms.
        if lease.sequence < 4
            && lease.until < lease.deadline
            && lease.until <= unix_now_ms()? + LEASE_MS / 2
        {
            lease.until = report(context, host, permit, lease, None, Vec::new())
                .await?
                .ok_or(Error::RequestConflict)?;
            lease.sequence += 1;
        }
    }
    let source = serde_json::json!({
        "commit": assignment.run.commit,
        "chunks": chunks,
        "sha256": format!("{:x}", digest.finalize()),
    });
    Ok((source, lease))
}

// The durable frame checkpoint survives a lost PUT reply. Sync the exact
// page intent before writing, then commit its manifest and the remaining
// frame together before releasing another step or result.
async fn publish_page(
    context: &Context,
    host: &Enrollment,
    record: &Record<'_>,
    log: Value,
    remainder: Option<(String, Value)>,
) -> Result<()> {
    let storage = context.storage().map_err(Error::sdk)?;
    let page = storage
        .transaction_sync(|s| Ok(record.reserve(&Transaction::alarm(s, unix_now_ms()?), log)?))
        .map_err(Error::sdk)?;
    storage.sync().await.map_err(Error::sdk)?;
    let server = host
        .server
        .get()
        .and_then(std::sync::Weak::upgrade)
        .ok_or(Error::Unavailable)?;
    let page = page.store(&server, record.run, record.job).await?;
    storage
        .transaction_sync(|s| {
            record.commit(&Transaction::alarm(s, unix_now_ms()?), page)?;
            if let Some((key, saved)) = remainder {
                s.put_json(&key, &saved)?;
            }
            Ok(())
        })
        .map_err(Error::sdk)?;
    storage.sync().await.map_err(Error::sdk)
}

// The runner ended without completing the job. Say so in the log.
// A failed job can be rerun by itself, unlike one whose lease ran out.
async fn stopped(
    context: &Context,
    host: &Enrollment,
    permit: &ExecutorPermit,
    lease: Lease,
    labels: &[String],
    mut end: End,
) -> Result<()> {
    if end == End::Expired && lease.until < lease.deadline {
        end = End::Lost;
    }
    let (run, job) = (&permit.assignment.run, permit.assignment.job);
    let storage = context.storage().map_err(Error::sdk)?;
    let position = storage
        .transaction_sync(|s| {
            let ctx = Transaction::alarm(s, unix_now_ms()?);
            Ok(action_logs::position(&ctx, run, job)?)
        })
        .map_err(Error::sdk)?;
    // No page is missing if the process failed after its final record.
    if let Some((index, part)) = position
        && let Some(label) = labels.get(index)
    {
        let stream = serde_json::json!({"bytes":0,"lines":[],"times_ms":[]});
        let log = serde_json::json!({"part":part,"exit":1,"stdout":stream,"stderr":stream});
        let record = Record {
            run,
            job,
            index,
            label: Some(label),
            visible: &host.visible(run),
            partial: false,
            seal: true,
            error: Some(match end {
                End::Capacity => "The server had no capacity to start the sandbox.",
                End::Unstarted => "The sandbox did not start. The server log has the cause.",
                End::Failed => "The runner stopped before this step finished.",
                End::Stopped => "The sandbox stopped before this step finished.",
                End::Memory => "The sandbox stopped because the job used all of its memory.",
                End::Expired => "The job reached its time limit.",
                End::Lost => "The runner lost its connection to Crab.",
            }),
        };
        publish_page(context, host, &record, log, None).await?;
    }
    // The lease ends within seconds and cancels the job.
    if end != End::Expired {
        let outcome = Outcome {
            failed: true,
            ..Default::default()
        };
        report(context, host, permit, lease, Some(outcome), Vec::new()).await?;
    }
    Ok(())
}

/// What one look at a job found.
enum Look {
    /// The job got further, and more can already be waiting.
    Moved,
    /// The runner works on something that can end at any moment.
    Quiet,
    /// Only another alarm can find news.
    Done,
    /// Nothing will complete the job any more.
    Lost,
}

/// A job that holds a permit for its sandbox.
struct Held {
    permit: ExecutorPermit,
    lease: Lease,
    labels: Vec<String>,
    /// Why the job ends if its lease runs out now.
    end: End,
}

impl Held {
    fn ready(&self) -> bool {
        matches!(&self.permit.evidence,
            Evidence::Catalog(child) if child.state == SandboxAllocationState::Ready)
    }

    // A runner that answers renews its lease long before, except at the time
    // limit of its job. It reports that limit itself.
    fn late(&self, lease: &Lease) -> Result<bool> {
        Ok((!self.ready() || lease.until < lease.deadline)
            && lease.until <= unix_now_ms()? + LAST_MS)
    }
}

/// Drives a granted job for one alarm turn.
pub(super) async fn drive(
    context: &Context,
    opening: &[tokio::sync::Mutex<()>],
    host: &Enrollment,
    run: &actions::Run,
    job: usize,
) -> Result<()> {
    follow(|| look(context, opening, host, run, job)).await
}

// Every alarm costs requests to object storage, so a turn goes on while its job
// moves. A step often ends soon after it starts. Look again after the job was
// quiet for as long as before, until the next alarm looks anyway.
async fn follow<F>(mut look: impl FnMut() -> F) -> Result<()>
where
    F: Future<Output = Result<Look>>,
{
    let turn = Duration::from_millis(actions::TURN_MS as u64);
    let started = tokio::time::Instant::now();
    let mut pause = None;
    while started.elapsed() < turn {
        match look().await? {
            Look::Moved => pause = Some(FIRST_PAUSE),
            Look::Quiet => {
                let Some(wait) = pause.filter(|wait| started.elapsed() + *wait < turn) else {
                    break;
                };
                tokio::time::sleep(wait).await;
                pause = Some(wait * 2);
            }
            Look::Done | Look::Lost => break,
        }
    }
    Ok(())
}

// Nobody would see why a job ended if a missing or dead sandbox only let its
// lease run out. Fail the job with the reason instead.
async fn look(
    context: &Context,
    opening: &[tokio::sync::Mutex<()>],
    host: &Enrollment,
    run: &actions::Run,
    job: usize,
) -> Result<Look> {
    let mut held = None;
    let found = advance(context, opening, host, run, job, &mut held).await;
    let Some(held) = held else { return found };
    let fine = match &found {
        Ok(Look::Moved | Look::Done) => true,
        Ok(Look::Quiet) => held.ready() && !held.late(&held.lease)?,
        Ok(Look::Lost) | Err(_) => false,
    };
    if fine {
        return found;
    }
    let gone = match &held.permit.evidence {
        Evidence::Catalog(child) => executor::gone(context, child).await.unwrap_or_default(),
        _ => None,
    };
    // This look can have renewed the lease or recorded newer evidence.
    let Ok(Some((evidence, lease))) = authority(context, &held.permit.assignment).await else {
        return found;
    };
    let lost = matches!(found, Ok(Look::Lost)) || held.late(&lease)?;
    let Some(end) = gone.or(lost.then_some(held.end)) else {
        return found;
    };
    if evidence != held.permit.evidence {
        return found;
    }
    let error = found.err();
    tracing::warn!(run=%run.key.run, job, ?end, ?error, "Actions sandbox lost");
    stopped(context, host, &held.permit, lease, &held.labels, end).await?;
    Ok(Look::Done)
}

async fn advance(
    context: &Context,
    opening: &[tokio::sync::Mutex<()>],
    host: &Enrollment,
    run: &actions::Run,
    job: usize,
    held: &mut Option<Held>,
) -> Result<Look> {
    let now = unix_now_ms()?;
    if !host.authorizes(run, now) || !host.installed(run) {
        return Err(Error::AccessDenied);
    }
    let arch = match std::env::consts::ARCH {
        "aarch64" => "ARM64",
        "x86_64" => "X64",
        _ => return Err(Error::Invalid("Unsupported Actions architecture")),
    };
    let runner = serde_json::json!({"os":"Linux", "arch":arch, "environment":"self-hosted"});
    let storage = context.storage().map_err(Error::sdk)?;
    let granted = || {
        let now = unix_now_ms()?;
        storage
            .transaction_sync(|s| Ok(actions::permits(&Transaction::alarm(s, now))?.contains(&job)))
            .map_err(Error::sdk)
    };
    // A command can end the job between two looks.
    if !granted()? {
        return Ok(Look::Done);
    }
    let prepare = |step, observation| {
        let request = actions::PrepareStep {
            run: run.clone(),
            job,
            step,
            observation,
        };
        let now = unix_now_ms()?;
        storage
            .transaction_sync(|s| Ok(request.instruction(&Transaction::alarm(s, now))?))
            .map_err(Error::sdk)
    };
    let first = prepare(
        0,
        Observation {
            runner: serde_json::from_value(runner.clone())?,
            files: Some(Default::default()),
            ..Default::default()
        },
    )?;
    let count = first.count;
    let mut step = serde_json::to_value(&first)?;
    let visible = host.visible(run);
    step["visible"] = serde_json::to_value(&visible)?;
    // The lease is assigned after reservation. Bind all static command
    // bytes first, then obtain the deadline only from Repository authority.
    let template = executor::command(step.clone(), runner.clone(), 0);
    let manifest = format!("{:x}", Sha256::digest(serde_json::to_vec(&template)?));
    let assignment = Assignment {
        run: run.clone(),
        job,
        executor: host.executor().to_owned(),
        manifest,
    };
    let target = Address::Repository(run.key.repository);
    let record = async |evidence| {
        command_from_alarm::<ExecutorPermit>(
            context,
            target,
            ExecutorPermit {
                assignment: assignment.clone(),
                evidence,
            },
        )
        .await
    };
    let (evidence, mut lease) = match authority(context, &assignment).await? {
        None => {
            // Do not cross the create gate on a replayed or uncertain claim.
            if !matches!(record(Evidence::Open).await?, Receipt::Reserve(_)) {
                return Ok(Look::Done);
            }
            let Some((Evidence::Open, lease)) = authority(context, &assignment).await? else {
                return Ok(Look::Done);
            };
            (Evidence::Open, lease)
        }
        Some(claim) => claim,
    };
    if lease.until <= unix_now_ms()? {
        return Ok(Look::Done);
    }
    let held = held.insert(Held {
        permit: ExecutorPermit {
            assignment: assignment.clone(),
            evidence: evidence.clone(),
        },
        lease,
        labels: first.labels.clone(),
        end: End::Unstarted,
    });
    let child = match evidence {
        Evidence::Open => {
            let name = assignment.name()?;
            let guard = opening
                .get(job)
                .ok_or(Error::RequestConflict)?
                .try_lock()
                .map_err(|_| Error::Unavailable)?;
            let retry = storage
                .transaction_sync(|s| {
                    actions::begin_open(&Transaction::alarm(s, now), job, &name)?;
                    executor::take_capacity_retry(s, &name)
                })
                .map_err(Error::sdk)?;
            storage.sync().await.map_err(Error::sdk)?;
            // A cancellation can commit during sync. Keep the last permit
            // check and open together so retirement cannot certify absence
            // while this activation can still create the named child.
            if lease.until <= unix_now_ms()? || !granted()? {
                return Ok(Look::Done);
            }
            let approval = run.enrollment.as_deref().ok_or(Error::RequestConflict)?;
            let result = executor::open(context, &name, approval, retry).await;
            drop(guard);
            let child = match result {
                Ok(child) => child,
                Err(error) => {
                    match error.downcast_ref::<SandboxFailure>().map(|f| f.kind) {
                        // The next alarm rechecks authority. Do not renew the
                        // lease or release a slot while waiting for placement.
                        Some(SandboxFailureKind::Capacity) => {
                            held.end = End::Capacity;
                            return Ok(Look::Quiet);
                        }
                        Some(SandboxFailureKind::Refused) => return Ok(Look::Lost),
                        _ => return Err(Error::sdk(error)),
                    }
                }
            };
            record(Evidence::Catalog(child.clone())).await?;
            if child.state != SandboxAllocationState::Ready {
                return Ok(Look::Moved);
            }
            // Continue in this alarm only after Repository acknowledges
            // the exact allocation and the original live lease.
            if authority(context, &assignment).await?
                != Some((Evidence::Catalog(child.clone()), lease))
                || lease.until <= unix_now_ms()?
            {
                return Ok(Look::Done);
            }
            child
        }
        Evidence::Catalog(child) if child.state == SandboxAllocationState::Reserved => {
            let Some(ready) = executor::reconcile_open(context, child)
                .await
                .map_err(Error::sdk)?
            else {
                return Ok(Look::Quiet);
            };
            record(Evidence::Catalog(ready)).await?;
            return Ok(Look::Moved);
        }
        Evidence::Catalog(child) if child.state == SandboxAllocationState::Ready => child,
        _ => return Ok(Look::Done),
    };
    let permit = ExecutorPermit {
        assignment: assignment.clone(),
        evidence: Evidence::Catalog(child.clone()),
    };
    held.permit.evidence = permit.evidence.clone();
    held.end = End::Lost;
    let launch = executor::launch(context, &child).map_err(Error::sdk)?;
    if launch == executor::Launch::Observe
        && Box::pin(heartbeat(context, host, &permit, lease)).await?
    {
        // Never report completion using the sequence from before renewal.
        return Ok(Look::Moved);
    }
    step["guard"] = serde_json::json!({"scope":child.execution_scope,"key":host.executor()});
    if step["step"]["uses"]
        .as_str()
        .is_some_and(|s| s.starts_with("actions/checkout@"))
        && launch == executor::Launch::Prepare
    {
        let server = host
            .server
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or(Error::Unavailable)?;
        match checkout::pack(&server, run).await {
            Ok(pack) => {
                let staged = stage_checkout(context, host, &permit, lease, pack);
                let (source, renewed) = Box::pin(staged).await?;
                step["source"] = source;
                lease = renewed;
            }
            // No retry can make this commit fit. Fail the step instead.
            Err(Error::Invalid(reason)) => step["error"] = reason.into(),
            Err(error) => return Err(error),
        }
        // A transfer may outlive the grant or ownership epoch. The signed
        // attempt binds the Git commit, not a particular pack encoding.
        if authority(context, &assignment).await? != Some((Evidence::Catalog(child.clone()), lease))
            || lease.until <= unix_now_ms()?
        {
            return Ok(Look::Done);
        }
    }
    if launch == executor::Launch::Prepare {
        Box::pin(super::artifact_transfer::stage(
            context, host, &permit, &mut lease, 0, &mut step,
        ))
        .await?;
        // A lost submit reply must never leave an unguarded command. Arm
        // the child host before crossing the managed execution boundary.
        deliver_lease(context, host, &child, lease.until).await?;
    }
    // Capacity retries keep the original signed expiry. Only an observed
    // running command can renew after staging.
    if launch != executor::Launch::Observe
        && (authority(context, &assignment).await?
            != Some((Evidence::Catalog(child.clone()), lease))
            || lease.until <= unix_now_ms()?)
    {
        return Ok(Look::Done);
    }
    let error = step["error"].clone();
    let cmd = executor::command(step, runner.clone(), lease.until);
    let turn = executor::advance(
        context,
        child.clone(),
        &assignment.manifest,
        launch,
        cmd,
        error,
    )
    .await
    .map_err(Error::sdk)?;
    let mut progress = match turn {
        executor::Turn::Wait => return Ok(Look::Quiet),
        executor::Turn::Moved => return Ok(Look::Moved),
        executor::Turn::Lost => return Ok(Look::Lost),
        executor::Turn::Stopped(end) => {
            stopped(context, host, &permit, lease, &first.labels, end).await?;
            return Ok(Look::Done);
        }
        executor::Turn::Page(progress) => progress,
    };
    let partial = progress.remainder.is_some();
    if (!partial && progress.observation["runner"] != runner) || progress.index >= count {
        return Err(Error::Invalid("Invalid Actions step observation"));
    }
    let mut record = Record {
        run,
        job,
        index: progress.index,
        label: first.labels.get(progress.index).map(String::as_str),
        visible: &visible,
        partial,
        seal: false,
        error: None,
    };
    let mut take = |field| {
        let fields = progress.observation.as_object_mut();
        fields.and_then(|fields| fields.remove(field))
    };
    // Consume the lines and their checkpoint together. The next frame syncs both.
    if partial && let Some(lines) = take("open") {
        storage
            .transaction_sync(|s| {
                record.append(&Transaction::alarm(s, unix_now_ms()?), lines)?;
                if let Some((key, saved)) = &progress.remainder {
                    s.put_json(key, saved)?;
                }
                Ok(())
            })
            .map_err(Error::sdk)?;
        return Ok(Look::Moved);
    }
    let mut log =
        take(if partial { "chunk" } else { "log" }).ok_or(Error::Invalid("Missing Actions log"))?;
    let observation = (!partial)
        .then(|| serde_json::from_value::<Observation>(progress.observation))
        .transpose()?;
    let next = progress.index + 1;
    let mut outcome = None;
    if let Some(observation) = observation.as_ref().filter(|_| next == count) {
        let request = actions::PrepareStep {
            run: run.clone(),
            job,
            step: progress.index,
            observation: observation.clone(),
        };
        let evaluated = storage
            .transaction_sync(|s| Ok(request.outcome(&Transaction::alarm(s, unix_now_ms()?))?))
            .map_err(Error::sdk)?;
        outcome = Some(evaluated.unwrap_or_else(|reason| {
            // As on GitHub, a broken output fails the job. The last page is
            // still open here and can name the reason.
            if !observation.failed {
                progress.error = Some(format!("A job output could not be evaluated: {reason}."));
                log["exit"] = 1.into();
            }
            Outcome {
                failed: true,
                ..Default::default()
            }
        }));
    }
    record.seal = next == count && progress.exit == Some(0) && !partial;
    record.error = progress.error.as_deref();
    publish_page(context, host, &record, log, progress.remainder).await?;
    let Some(observation) = observation else {
        return Ok(Look::Moved);
    };
    if let Some(exit) = progress.exit
        && (next < count || exit != 0)
    {
        let end = End::of(exit);
        stopped(context, host, &permit, lease, &first.labels, end).await?;
        return Ok(Look::Done);
    }
    let Some(outcome) = outcome else {
        let instruction = prepare(next, observation)?;
        if authority(context, &assignment).await? != Some((Evidence::Catalog(child.clone()), lease))
            || lease.until <= unix_now_ms()?
        {
            return Ok(Look::Done);
        }
        let mut value = serde_json::to_value(instruction)?;
        Box::pin(super::artifact_transfer::stage(
            context, host, &permit, &mut lease, next, &mut value,
        ))
        .await?;
        executor::resume(context, child, progress.index, value)
            .await
            .map_err(Error::sdk)?;
        return Ok(Look::Moved);
    };
    if progress.exit.is_none() {
        return Ok(Look::Quiet);
    }
    let caches = if outcome.failed || run.pull.is_some() {
        Vec::new()
    } else {
        Box::pin(super::artifact_transfer::save_caches(
            context, host, &permit, &mut lease,
        ))
        .await?
    };
    report(context, host, &permit, lease, Some(outcome), caches).await?;
    Ok(Look::Done)
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn a_turn_follows_a_moving_job_and_leaves_a_quiet_one_to_the_next_alarm() {
    // The times at which a turn looks, for a job that answers in this order.
    let looks = async |found: &str| {
        let started = tokio::time::Instant::now();
        let mut times = Vec::new();
        follow(|| {
            let answer = found.chars().nth(times.len());
            times.push(started.elapsed().as_millis());
            async move {
                Ok(match answer {
                    Some('m') => Look::Moved,
                    Some('d') => Look::Done,
                    _ => Look::Quiet,
                })
            }
        })
        .await
        .unwrap();
        times
    };
    assert_eq!(looks("").await, [0]);
    assert_eq!(looks("mmd").await, [0, 0, 0]);
    assert_eq!(looks("m").await, [0, 0, 100, 300, 700, 1500]);
    // Each sign of progress starts with short pauses again.
    assert_eq!(looks("m  m d").await, [0, 0, 100, 300, 300, 400]);
}
