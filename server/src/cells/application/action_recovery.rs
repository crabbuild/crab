use super::*;
use crate::cells::enrollment::ExecutionPolicy;
use crate::cells::repository::actions as queue;
use crate::cells::{loaded, unix_now_ms};

pub(super) async fn repository(context: &Context, host: Option<&RepositoryHost>) -> Result<()> {
    let storage = context.storage().map_err(Error::sdk)?;
    let now = unix_now_ms()?;
    let paused = storage
        .transaction_sync(|s| Ok(queue::paused(&Transaction::alarm(s, now))?))
        .map_err(Error::sdk)?;
    if let Some(host) = host.filter(|_| !paused)
        && let Some(event) = storage
            .transaction_sync(|s| {
                let mut ctx = Transaction::alarm(s, now);
                ctx.executor = host.execution_policy();
                for due in [
                    queue::push::due,
                    queue::pull::due,
                    queue::refresh::due,
                    queue::captures::due,
                    queue::schedules::due,
                    queue::lines::due,
                ] {
                    if let Some(work) = due(&mut ctx)? {
                        return Ok(Some(work));
                    }
                }
                Ok(None)
            })
            .map_err(Error::sdk)?
    {
        storage.sync().await.map_err(Error::sdk)?;
        if host.source_work.try_send(event).is_err() {
            tracing::warn!("Actions event planning deferred");
        }
    }
    if let Some(host) = host
        && let Some(receipt) = storage
            .transaction_sync(|s| Ok(queue::cache::due(&Transaction::alarm(s, now))?))
            .map_err(Error::sdk)?
    {
        // Close restore admission before DELETE. The worker acknowledges
        // this same Repository, so never await its reply inside the alarm.
        storage.sync().await.map_err(Error::sdk)?;
        if host
            .source_work
            .try_send(queue::push::Work::DeleteCache(receipt))
            .is_err()
        {
            tracing::warn!(run=%receipt.source.run,"Actions cache collection deferred");
        }
    }
    let work = storage
        .transaction_sync(|s| {
            let mut ctx = Transaction::alarm(s, now);
            ctx.executor = host.and_then(RepositoryHost::execution_policy);
            Ok(queue::due(&ctx)?)
        })
        .map_err(Error::sdk)?;
    let Some((delivery, retry)) = work else {
        return Ok(());
    };
    // The retry is durable before crossing the native output gate.
    let (key, delivered, result) = match delivery {
        queue::Delivery::Grant(grant) => {
            let key = grant.run.key;
            let jobs = grant.jobs.clone();
            let result =
                command_from_alarm::<actions::Grant>(context, Address::ActionRun(key), grant).await;
            if !matches!(result, Ok(saved) if saved == key) {
                tracing::warn!(run=%key.run,"Actions permit delivery pending");
                return Ok(());
            }
            let now = unix_now_ms()?;
            return storage
                .transaction_sync(|s| {
                    Ok(queue::granted(
                        &Transaction::alarm(s, now),
                        key,
                        &jobs,
                        retry,
                    )?)
                })
                .map_err(Error::sdk);
        }
        queue::Delivery::Start(capture) => {
            let key = capture.run.key;
            (
                key,
                None,
                command_from_alarm::<actions::Start>(context, Address::ActionRun(key), *capture)
                    .await,
            )
        }
        queue::Delivery::Apply(cancel) => {
            let key = cancel.run.key;
            (
                key,
                Some(cancel.scope.clone()),
                command_from_alarm::<actions::Apply>(context, Address::ActionRun(key), cancel)
                    .await,
            )
        }
    };
    let Some(demand) = result.ok().filter(|saved| saved.key == key) else {
        tracing::warn!(run=%key.run,start=delivered.is_none(),"Actions delivery pending");
        return Ok(());
    };
    let now = unix_now_ms()?;
    storage
        .transaction_sync(|s| {
            let mut ctx = Transaction::alarm(s, now);
            ctx.executor = host.and_then(RepositoryHost::execution_policy);
            Ok(queue::acknowledged(&mut ctx, demand, retry, delivered)?)
        })
        .map_err(Error::sdk)
}

// Running jobs need an alarm every few seconds. Loading the run again for each
// of them costs more than keeping it, and can outlast the lease of a job.
fn stay_loaded(context: &Context, cell: &ApplicationCell, running: bool) -> Result<()> {
    let executor = cell.owner.as_ref().and_then(|h| h.executor.as_ref());
    let mut hold = cell
        .running
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match executor {
        Some(executor) if running => {
            if hold.is_none() {
                let scope = &context.identity().ok_or(Error::Unavailable)?.scope;
                let limit = std::time::Duration::from_millis(queue::RUN_MS.unsigned_abs());
                *hold = Some(loaded::hold(scope, executor.closing.clone(), limit)?);
            }
        }
        _ => *hold = None,
    }
    Ok(())
}

pub(super) async fn run(context: &Context, cell: &ApplicationCell) -> Result<()> {
    let (opening, host) = (&cell.opening[..], cell.owner.as_deref());
    let executor = host.and_then(|h| h.executor.as_deref());
    let storage = context.storage().map_err(Error::sdk)?;
    let now = unix_now_ms()?;
    let work = storage
        .transaction_sync(|s| {
            let mut ctx = Transaction::alarm(s, now);
            ctx.executor = host.and_then(RepositoryHost::execution_policy);
            Ok(actions::due(&ctx)?)
        })
        .map_err(Error::sdk)?;
    // Siblings of a retiring job can still run.
    if !matches!(work, Some(actions::Work::Retire(..))) {
        let running = matches!(work, Some(actions::Work::Dispatch(..)));
        if let Err(error) = stay_loaded(context, cell, running) {
            tracing::warn!(%error, "Actions run can be unloaded while its jobs run");
        }
    }
    let Some(work) = work else { return Ok(()) };
    let (run, jobs) = match &work {
        actions::Work::Purge(key, targets) => {
            use crate::cells::action_output::Delete;
            storage.sync().await.map_err(Error::sdk)?;
            for &target in targets {
                let (done, ack) = tokio::sync::oneshot::channel();
                let request = Delete {
                    key: *key,
                    target,
                    done,
                };
                // A failed handoff or lost deletion reply leaves the exact key
                // charged. Do not block log collection on a busy storage worker.
                if let Some(host) = host
                    && host
                        .source_work
                        .try_send(queue::push::Work::DeleteOutput(request))
                        .is_ok()
                    && matches!(
                        tokio::time::timeout(std::time::Duration::from_secs(10), ack).await,
                        Ok(Ok(()))
                    )
                {
                    storage
                        .transaction_sync(|s| Ok(target.collected(&Transaction::alarm(s, now))?))
                        .map_err(Error::sdk)?;
                }
            }
            return Ok(());
        }
        actions::Work::Dispatch(run, jobs) => {
            storage.sync().await.map_err(Error::sdk)?;
            if let Some(executor) = executor {
                if executor.revoked(run, now) {
                    // Its granted jobs would keep their slots until the run
                    // deadline. The next alarm retires what is running.
                    return storage
                        .transaction_sync(|s| Ok(actions::revoke(&Transaction::alarm(s, now))?))
                        .map_err(Error::sdk);
                }
                // Both leases run during provider I/O. Join the bounded grant
                // here so an error never drops a sibling's pending operation.
                let mut pending = Vec::with_capacity(jobs.len());
                for &job in jobs {
                    pending.push(async move {
                        if let Err(error) =
                            action_dispatch::drive(context, opening, executor, run, job).await
                        {
                            tracing::warn!(run=%run.key.run, job, ?error, "Actions dispatch pending");
                        }
                    });
                }
                futures_util::future::join_all(pending).await;
            }
            return Ok(());
        }
        actions::Work::Retire(run, jobs) => (run, Some(jobs)),
        actions::Work::Finish(run, _) => (run, None),
    };
    // A local timeout must be durable before crossing the sandbox boundary.
    storage.sync().await.map_err(Error::sdk)?;
    if let Err(error) = retire(context, opening, run, jobs).await {
        tracing::warn!(run=%run.key.run, ?error, "Actions executor retirement pending");
        return Ok(());
    }
    if let Some(executor) = executor {
        for next in executor.turns.leave(run.key, jobs) {
            wake(context, next).await;
        }
    }
    if let Some(jobs) = jobs {
        return storage
            .transaction_sync(|s| Ok(actions::retired(&Transaction::alarm(s, now), jobs, run)?))
            .map_err(Error::sdk);
    }
    let actions::Work::Finish(run, status) = work else {
        return Err(Error::RequestConflict);
    };
    let key = run.key;
    let result = command_from_alarm::<queue::Finish>(
        context,
        Address::Repository(key.repository),
        (run, status),
    )
    .await;
    if !matches!(result,Ok(saved) if saved==key) {
        tracing::warn!(run=%key.run,"Actions result delivery pending");
        return Ok(());
    }
    storage
        .transaction_sync(|s| Ok(actions::delivered(&Transaction::alarm(s, now))?))
        .map_err(Error::sdk)
}

// The run can belong to any repository and its server can be gone. It looks for
// its turn on its own later, so do not keep the siblings of this job waiting.
async fn wake(context: &Context, run: actions::Key) {
    let target = Address::ActionRun(run);
    let woken = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        command_from_alarm::<actions::Wake>(context, target, run),
    );
    if !matches!(woken.await, Ok(Ok(()))) {
        tracing::warn!(run=%run.run, "Actions run waits for its next alarm");
    }
}

// Only the original ActionRun has provider authority over its catalog.
// Missing evidence for a bound child always keeps the Repository charge.
async fn retire(
    context: &Context,
    opening: &[tokio::sync::Mutex<()>],
    run: &actions::Run,
    jobs: Option<&std::collections::BTreeSet<usize>>,
) -> Result<()> {
    use queue::permits::{Active, Evidence, ExecutorPermit};
    let target = Address::Repository(run.key.repository);
    let request = Request {
        target,
        operation: Active::ID,
        mutation: None,
        minimum: None,
        input: serde_json::to_value(run)?,
    };
    let active: Vec<ExecutorPermit> =
        serde_json::from_value(fetch_cell(context, request).await?.output)?;
    let mut pending = false;
    for permit in active {
        if jobs.is_some_and(|jobs| !jobs.contains(&permit.assignment.job)) {
            continue;
        }
        let original = match permit.evidence {
            Evidence::Catalog(child) => child,
            Evidence::Open if run.enrollment.is_some() => {
                let job = permit.assignment.job;
                let now = unix_now_ms()?;
                let intent = context
                    .storage()
                    .map_err(Error::sdk)?
                    .transaction_sync(|s| {
                        Ok(actions::revoked_opening(&Transaction::alarm(s, now), job)?)
                    })
                    .map_err(Error::sdk)?;
                let child = if let Some(name) = intent {
                    if name != permit.assignment.name()? {
                        pending = true;
                        continue;
                    }
                    let catalog = cellule::sdk::containers::SandboxCatalog::open(context)
                        .map_err(Error::sdk)?;
                    if jobs.is_some() {
                        // Revocation is durable and Grant rejects cancelled jobs.
                        // Exclude an earlier open here. Cellar fences retired
                        // activations and checkpoints reservations before I/O.
                        let _guard = opening
                            .get(job)
                            .ok_or(Error::RequestConflict)?
                            .try_lock()
                            .map_err(|_| Error::Unavailable)?;
                        catalog.get(context, &name).map_err(Error::sdk)?
                    } else {
                        let child = catalog.get(context, &name).map_err(Error::sdk)?;
                        if child.is_none() && !close_unreserved(context, &catalog, &name).await? {
                            pending = true;
                            continue;
                        }
                        child
                    }
                } else {
                    None
                };
                let Some(child) = child else {
                    let proof = ExecutorPermit {
                        assignment: permit.assignment,
                        evidence: Evidence::NotStarted,
                    };
                    command_from_alarm::<ExecutorPermit>(context, target, proof).await?;
                    continue;
                };
                // A lost open reply can leave a reservation or even a ready
                // command. Rebind only the original never-reused generation.
                if child.generation != 1 {
                    pending = true;
                    continue;
                }
                let proof = ExecutorPermit {
                    assignment: permit.assignment.clone(),
                    evidence: Evidence::Catalog(child.clone()),
                };
                command_from_alarm::<ExecutorPermit>(context, target, proof).await?;
                child
            }
            _ => {
                pending = true;
                continue;
            }
        };
        let Some(deleted) =
            crate::cells::executor::retire(context, original, &permit.assignment.manifest)
                .await
                .map_err(Error::sdk)?
        else {
            pending = true;
            continue;
        };
        let proof = ExecutorPermit {
            assignment: permit.assignment,
            evidence: Evidence::Catalog(deleted),
        };
        command_from_alarm::<ExecutorPermit>(context, target, proof).await?;
    }
    if pending {
        return Err(Error::Unavailable);
    }
    Ok(())
}

// The open intent can survive a crash before Cellar reserves a child.
// Close admission permanently and require every child to be retired before
// trusting absence. A racing reservation retains its name even after deletion.
async fn close_unreserved(
    context: &Context,
    catalog: &cellule::sdk::containers::SandboxCatalog,
    name: &str,
) -> Result<bool> {
    catalog
        .begin_retirement(context)
        .await
        .map_err(Error::sdk)?;
    catalog
        .finish_retirement(context)
        .await
        .map_err(Error::sdk)?;
    Ok(catalog.get(context, name).map_err(Error::sdk)?.is_none())
}
