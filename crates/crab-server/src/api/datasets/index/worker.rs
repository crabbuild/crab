use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex as SyncMutex,
};

use tokio::{
    sync::{OwnedSemaphorePermit, mpsc},
    time::{Instant, MissedTickBehavior},
};

use super::*;
use crate::cells::{Address, RepositoryCell, organization::dataset_admission};
use dataset_jobs::Update;

const RECONCILE_CONCURRENCY: usize = 4;
const REFRESH_INTERVAL: Duration = Duration::from_secs(15);

async fn discover_head(server: &Server, repo: &Repository) {
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let window = async {
        // Follow snapshots that other probes verified. Probing every
        // repository each pass costs origin LISTs even when idle.
        let observed = repo.observed(server, &cancel).await?.source.source_token;
        if repo.dataset_source.lock().await.as_ref() == Some(&observed) {
            return Ok(());
        }
        let data = match open(server, repo, None, &cancel).await {
            Ok(data) => data,
            Err(problem) if without_manifest(&problem) => {
                *repo.dataset_source.lock().await = Some(observed);
                return Ok(());
            }
            Err(problem) => return Err(problem),
        };
        data.operation.finish(Ok(())).await?;
        for split in data.manifest.splits().filter(|split| split.viewer) {
            let key = Key::new(repo, data.snapshot.commit_oid(), &split);
            if observe(server, repo, &key).await?.is_none() {
                if !admit(server, repo, &key).await? {
                    // Admission is full; retry this source on a later pass.
                    return Ok(());
                }
                server.dataset_indexes.wake();
            }
        }
        // `open` may have probed a newer snapshot; recording the older token
        // only makes the next pass check that snapshot once more.
        *repo.dataset_source.lock().await = Some(observed);
        Ok::<_, Problem>(())
    };
    tokio::select! {
        () = cancel.cancelled() => {},
        _ = tokio::time::timeout(DEADLINE, window) => {},
    }
}

/// Whether the default branch has no usable manifest, which only a new source can change.
fn without_manifest(problem: &Problem) -> bool {
    use crab_remote_git::{Error, RevisionError};
    match problem {
        Problem::Manifest(_) => true,
        Problem::Api(error) => matches!(
            **error,
            ApiError::Remote(
                Error::EmptyRepository
                    | Error::PathNotFound
                    | Error::EntryNotBlob { .. }
                    | Error::Revision {
                        reason: RevisionError::NotFound
                    }
            )
        ),
        _ => false,
    }
}

pub(in crate::api::datasets) struct PreparationLease<'a> {
    cell: &'a RepositoryCell,
    target: &'a dataset_jobs::Target,
    claim: dataset_jobs::Claimed,
    yield_at: Instant,
}

impl PreparationLease<'_> {
    pub(in crate::api::datasets) fn should_yield(&self, progress: dataset_jobs::Progress) -> bool {
        // Rotate tenants after one inventory page worth of work even on a
        // warm cache. Timed handoff protects slower jobs from hard expiry.
        let start = self.progress().map_or(0, |previous| previous.shards);
        progress.shards < progress.total_shards
            && (Instant::now() >= self.yield_at
                || progress.shards.saturating_sub(start) >= sharded::MAX_SHARDS_PER_PAGE as u32)
    }

    pub(in crate::api::datasets) fn progress(&self) -> Option<dataset_jobs::Progress> {
        self.claim.progress
    }

    async fn advance(&self, update: Update) -> Result<bool, Problem> {
        let outcome = self
            .cell
            .client
            .command::<dataset_jobs::Advance>(
                self.cell.target,
                app::mutation_identity()?,
                dataset_jobs::LeaseUpdate {
                    target: self.target.clone(),
                    attempt: self.claim.attempt,
                    update,
                },
            )
            .await
            .map_err(app::Error::Cell)?;
        Ok(outcome.output)
    }

    pub(in crate::api::datasets) async fn checkpoint(
        &self,
        progress: dataset_jobs::Progress,
        page: dataset_jobs::CheckpointPage,
    ) -> Result<(), Problem> {
        if !self
            .advance(Update::Checkpoint {
                total_shards: progress.total_shards,
                ordinal: progress.pages,
                page,
            })
            .await?
        {
            return Err(Error::Cancelled.into());
        }
        Ok(())
    }

    pub(in crate::api::datasets) async fn checkpoints(
        &self,
        start: u32,
    ) -> Result<Vec<dataset_jobs::CheckpointPage>, Problem> {
        let outcome = self
            .cell
            .client
            .query::<dataset_jobs::Checkpoints>(
                self.cell.target,
                None,
                dataset_jobs::CheckpointQuery {
                    target: self.target.clone(),
                    attempt: self.claim.attempt,
                    start,
                },
            )
            .await
            .map_err(app::Error::Cell)?;
        outcome.output.ok_or_else(|| Error::Cancelled.into())
    }
}

struct DuePreparation {
    cell: RepositoryCell,
    target: dataset_jobs::Target,
}

async fn due(server: &Server, repo: &Repository) -> Result<Option<DuePreparation>, Problem> {
    let cell = app::repository_cell(server, repo)?;
    let due = cell
        .client
        .query::<dataset_jobs::Due>(cell.target, None, scope(repo))
        .await
        .map_err(app::Error::Cell)?;
    Ok(due.output.map(|target| DuePreparation { cell, target }))
}

#[cfg(test)]
pub(in crate::api::datasets) async fn prepare_due(
    server: &Server,
    repo: &Repository,
) -> Result<bool, Problem> {
    let Some(due) = due(server, repo).await? else {
        return Ok(false);
    };
    let Ok(permit) = server.maintenance_admission.clone().try_acquire_owned() else {
        return Ok(false);
    };
    prepare_target(server, repo, &due, permit).await
}

async fn prepare_target(
    server: &Server,
    repo: &Repository,
    due: &DuePreparation,
    _permit: OwnedSemaphorePermit,
) -> Result<bool, Problem> {
    let DuePreparation { cell, target } = due;
    let ticket = if let Some(organization) = repo.owning_organization() {
        let outcome = cell
            .client
            .command::<dataset_admission::Reserve>(
                Address::Organization(organization),
                app::mutation_identity()?,
                target.clone(),
            )
            .await
            .map_err(app::Error::Cell)?;
        let Some(ticket) = outcome.output else {
            return Ok(false);
        };
        Some(ticket)
    } else {
        None
    };
    let mut can_return_ticket = true;
    let result = prepare_claimed(
        server,
        repo,
        cell,
        target,
        ticket.as_ref(),
        &mut can_return_ticket,
    )
    .await;
    if let Some(ticket) =
        ticket.filter(|_| can_return_ticket && !server.cancellation.is_cancelled())
    {
        // The Cell gate proves the fence before the Organization Cell frees
        // capacity. This also covers an uncertain claim or publication reply.
        if let Err(error) = return_ticket(cell, ticket).await {
            tracing::warn!(repository_id = %repo.id, %error, "Dataset reservation remains queued for recovery");
        }
    }
    result
}

async fn return_ticket(
    cell: &RepositoryCell,
    ticket: dataset_admission::Ticket,
) -> Result<(), Problem> {
    cell.client
        .command::<dataset_jobs::FenceTicket>(
            cell.target,
            app::mutation_identity()?,
            ticket.clone(),
        )
        .await
        .map_err(app::Error::Cell)?;
    cell.client
        .command::<dataset_admission::Release>(
            Address::Organization(ticket.organization),
            app::mutation_identity()?,
            ticket,
        )
        .await
        .map_err(app::Error::Cell)?;
    Ok(())
}

async fn prepare_claimed(
    server: &Server,
    repo: &Repository,
    cell: &RepositoryCell,
    target: &dataset_jobs::Target,
    ticket: Option<&dataset_admission::Ticket>,
    can_return_ticket: &mut bool,
) -> Result<bool, Problem> {
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let claim = cell
        .client
        .command::<dataset_jobs::Claim>(
            cell.target,
            app::mutation_identity()?,
            dataset_jobs::ClaimRequest {
                target: target.clone(),
                ticket: ticket.cloned(),
            },
        )
        .await
        .map_err(app::Error::Cell)?;
    let Some(claim) = claim.output else {
        return Ok(false);
    };
    let key = Key {
        scope: target.scope,
        commit: gix_hash::ObjectId::from_hex(target.split.commit.as_bytes())
            .map_err(|_| Error::Invalid)?,
        config: target.split.config.clone(),
        split: target.split.split.clone(),
    };
    let lease = PreparationLease {
        cell,
        target,
        // Leave time for cleanup and the fenced Cell transition before the hard timeout.
        yield_at: Instant::now() + Duration::from_millis(claim.work_ms * 4 / 5),
        claim,
    };
    let renewal = Duration::from_secs(20);
    let mut heartbeat = tokio::time::interval_at(Instant::now() + renewal, renewal);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let renew = async {
        loop {
            heartbeat.tick().await;
            if !lease.advance(Update::Renew).await? {
                return Ok::<_, Problem>(());
            }
        }
    };
    let work = tokio::time::timeout(
        Duration::from_millis(lease.claim.work_ms),
        prepare(server, repo, &key, &lease, &cancel),
    );
    // Timeout, shutdown and lease loss may leave source workers draining.
    // The durable alarm fences the claim after the ticket's drain interval.
    *can_return_ticket = false;
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => return Ok(false),
        result = renew => {
            result?;
            return Ok(true);
        }
        result = work => result,
    };
    *can_return_ticket = result.is_ok();
    let update = match result {
        Ok(Ok(update)) => update,
        Ok(Err(error)) => {
            tracing::debug!(repository_id = %repo.id, commit = %key.commit, ?error, "Dataset preparation deferred");
            Update::Retry
        }
        Err(_) => {
            tracing::debug!(repository_id = %repo.id, commit = %key.commit, "Dataset preparation timed out");
            Update::Retry
        }
    };
    cancel.cancel();
    if server.cancellation.is_cancelled() {
        return Ok(false);
    }
    lease.advance(update).await?;
    Ok(true)
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Tenant {
    Organization(uuid::Uuid),
    Namespace(String),
}

impl Tenant {
    fn of(repo: &Repository) -> Self {
        if let Some(id) = repo.owning_organization() {
            return Self::Organization(id);
        }
        Self::Namespace(
            repo.personal_namespace
                .as_ref()
                .unwrap_or(&repo.config.owner)
                .clone(),
        )
    }
}

#[derive(Default)]
struct DispatchOrder {
    first_tenant: Option<Tenant>,
    offered: BTreeMap<Tenant, uuid::Uuid>,
}

impl DispatchOrder {
    fn round(&mut self, repositories: Vec<Arc<Repository>>) -> Vec<(Tenant, Arc<Repository>)> {
        let mut tenants = BTreeMap::<Tenant, Vec<Arc<Repository>>>::new();
        for repo in repositories {
            tenants.entry(Tenant::of(&repo)).or_default().push(repo);
        }
        self.offered
            .retain(|tenant, _| tenants.contains_key(tenant));
        let mut tenants: Vec<_> = tenants.into_iter().collect();
        if let Some(previous) = &self.first_tenant {
            let next = tenants.partition_point(|(tenant, _)| tenant <= previous);
            tenants.rotate_left(next);
        }
        self.first_tenant = tenants.first().map(|(tenant, _)| tenant.clone());
        let mut turns: VecDeque<_> = tenants
            .into_iter()
            .map(|(tenant, mut repos)| {
                repos.sort_unstable_by_key(|repo| repo.id);
                if let Some(previous) = self.offered.get(&tenant) {
                    let next = repos.partition_point(|repo| repo.id <= *previous);
                    repos.rotate_left(next);
                }
                (tenant, VecDeque::from(repos))
            })
            .collect();
        std::iter::from_fn(|| {
            let (tenant, mut repos) = turns.pop_front()?;
            let repo = repos.pop_front()?;
            if !repos.is_empty() {
                turns.push_back((tenant.clone(), repos));
            }
            Some((tenant, repo))
        })
        .collect()
    }
}

#[derive(Default)]
struct PendingTenants(SyncMutex<BTreeSet<Tenant>>);

impl PendingTenants {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeSet<Tenant>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

struct QueuedPreparation<'a> {
    pending: &'a PendingTenants,
    tenant: Tenant,
    due: DuePreparation,
}

impl Drop for QueuedPreparation<'_> {
    fn drop(&mut self) {
        self.pending.lock().remove(&self.tenant);
    }
}

fn refresh() -> tokio::time::Interval {
    let mut interval = tokio::time::interval(REFRESH_INTERVAL);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    interval
}

async fn discover(server: &Server) {
    let mut refresh = refresh();
    loop {
        refresh.tick().await;
        stream::iter(server.repositories.values())
            .for_each_concurrent(RECONCILE_CONCURRENCY, |repo| async move {
                discover_head(server, &repo).await;
            })
            .await;
    }
}

async fn enqueue<'a>(
    server: &Server,
    pending: &'a PendingTenants,
    queue: mpsc::Sender<QueuedPreparation<'a>>,
) {
    let mut refresh = refresh();
    let mut order = DispatchOrder::default();
    loop {
        tokio::select! {
            _ = refresh.tick() => {},
            () = server.dataset_indexes.wake.notified() => {},
        };
        let candidates = stream::iter(order.round(server.repositories.values()))
            .map(|(tenant, repo)| async move {
                if pending.lock().contains(&tenant) {
                    return None;
                }
                match due(server, &repo).await {
                    Ok(due) => due.map(|due| (tenant, due)),
                    Err(error) => {
                        tracing::debug!(repository_id = %repo.id, %error, "Dataset preparation reconciliation deferred");
                        None
                    }
                }
            }).buffered(RECONCILE_CONCURRENCY);
        tokio::pin!(candidates);
        let mut offered = BTreeSet::new();
        while let Some(next) = candidates.next().await {
            let Some((tenant, due)) = next else {
                continue;
            };
            if offered.contains(&tenant) || !pending.lock().insert(tenant.clone()) {
                continue;
            }
            offered.insert(tenant.clone());
            order
                .offered
                .insert(tenant.clone(), due.target.scope.repository);
            if queue
                .send(QueuedPreparation {
                    pending,
                    tenant,
                    due,
                })
                .await
                .is_err()
            {
                return;
            }
        }
    }
}

async fn dispatch(server: &Server, mut queue: mpsc::Receiver<QueuedPreparation<'_>>) {
    stream::poll_fn(|cx| queue.poll_recv(cx))
        .then(|job| async move {
            // Wait at the head of the queue so a later tenant cannot take
            // a newly available maintenance permit ahead of this one.
            let permit = server
                .maintenance_admission
                .clone()
                .acquire_owned()
                .await
                .ok();
            (job, permit)
        })
        .for_each_concurrent(RECONCILE_CONCURRENCY, |(job, permit)| async move {
            if let Some(permit) = permit {
                run_queued(server, job, permit).await;
            }
        })
        .await;
}

async fn run_queued(server: &Server, job: QueuedPreparation<'_>, permit: OwnedSemaphorePermit) {
    let Some(repo) = server.repositories.by_id(job.due.target.scope.repository) else {
        return;
    };
    if scope(&repo) != job.due.target.scope || Tenant::of(&repo) != job.tenant {
        return;
    }
    let result = prepare_target(server, &repo, &job.due, permit).await;
    // Release the guard before waking reconciliation for the next turn.
    drop(job);
    match result {
        Ok(true) => server.dataset_indexes.wake(),
        Ok(false) => {}
        Err(error) => {
            tracing::debug!(repository_id = %repo.id, %error, "Dataset preparation attempt deferred")
        }
    }
}

pub(crate) async fn run(server: Arc<Server>) -> crate::Result<()> {
    let pending = PendingTenants::default();
    let (send, receive) = mpsc::channel(RECONCILE_CONCURRENCY);
    tokio::select! {
        () = server.cancellation.cancelled() => {},
        () = discover(&server) => {},
        () = enqueue(&server, &pending, send) => {},
        () = dispatch(&server, receive) => {},
    }
    Ok(())
}
