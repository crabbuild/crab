use std::{
    future::Future,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use crab_remote::checkpoint::{CheckpointError, CheckpointOutcome, Publisher};
use crab_remote_git::{RemoteGitRuntime, RepositoryIdentity, RepositoryOptions};
use crab_storage::{Store, StoreLayout};
use crab_write::capsule_protocol::RootTransitionObserver;
use tokio::{sync::Semaphore, time::Instant};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::history::Recordable;
use crate::{cells::repository::projection::SourceIdentity, git::receive::push_log::PushLog};

pub(super) const CAPSULE_THRESHOLD: u32 = 32;
pub(crate) const FOREGROUND_CAPSULE_THRESHOLD: u32 = 56;
const PASS_BUDGET: Duration = Duration::from_secs(3 * 60);
/// The most bytes of pending pushes that this server opens, also for a checkpoint.
const CHECKPOINT_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Pending bytes that make a checkpoint due however few pushes hold them. Released
/// clients show a file only while less than 128 MiB are pending.
pub(crate) const DUE_BYTES: u64 = 64 * 1024 * 1024;
/// Pending bytes at which the next push waits for a checkpoint.
const FOREGROUND_BYTES: u64 = CHECKPOINT_BYTES / 2;
/// The least time between two passes that follow branch moves.
pub(super) const BRANCH_MOVE_INTERVAL: Duration = Duration::from_secs(30);
/// How many times as long as an index build its repository rests before one that no
/// reader waits for. Such builds then take less than a twentieth of the time.
const INDEX_REST: u32 = 20;
/// The longest rest after a first failed build. Each further failure doubles it.
const FAILURE_REST: Duration = Duration::from_secs(30);

/// Whether a push that moves these refs has to wait for a checkpoint first.
///
/// `limit` is the number of pushes that one ref may have pending.
pub(crate) fn is_full<'a>(
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    mut refs: impl Iterator<Item = &'a str>,
    limit: u32,
) -> bool {
    view.frontier_bytes() >= FOREGROUND_BYTES
        || refs.any(|name| view.ref_capsule_count(name) >= limit)
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("repository checkpoint cancelled")]
    Cancelled,
    #[error("repository checkpoint failed")]
    Checkpoint(#[source] CheckpointError),
    #[error("repository browse indexing failed")]
    Browse(#[from] crab_remote::browse_indexes::Error),
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy)]
pub(crate) enum Pass {
    /// Only a checkpoint, if at least this many pushes are pending.
    ForegroundCheckpoint(u32),
    BackgroundMaintenance,
}

async fn publish(
    layout: &StoreLayout<Store>,
    pass: Pass,
    cancel: &CancellationToken,
    publisher: Publisher<'_>,
) -> Result<Option<CheckpointOutcome>> {
    let result = match pass {
        Pass::ForegroundCheckpoint(least) => {
            crab_remote::checkpoint::publish_capsule_checkpoint_observed(
                layout,
                least,
                CHECKPOINT_BYTES,
                cancel,
                publisher,
            )
            .await
            .map(|result| result.work)
        }
        Pass::BackgroundMaintenance => {
            crab_remote::checkpoint::maintain_capsule_repository_observed(
                layout,
                CAPSULE_THRESHOLD,
                DUE_BYTES,
                CHECKPOINT_BYTES,
                cancel,
                publisher,
            )
            .await
        }
    };
    finish_checkpoint(result, pass)
}

/// The outcome of a checkpoint, or nothing if a background pass has to come again.
fn finish_checkpoint(
    result: std::result::Result<CheckpointOutcome, CheckpointError>,
    pass: Pass,
) -> Result<Option<CheckpointOutcome>> {
    match result {
        Ok(outcome) => Ok(Some(outcome)),
        Err(CheckpointError::Cancelled) => Err(Error::Cancelled),
        // A competing Git publication or root mutation still owns its Cell
        // reservation. A background pass can defer while foreground publishes
        // must continue to report why they could not free the frontier.
        Err(CheckpointError::Write(crab_write::WriteError::PublicationAuthority(source)))
            if matches!(pass, Pass::BackgroundMaintenance)
                && matches!(
                    source.downcast_ref::<crate::billing::Error>(),
                    Some(crate::billing::Error::RootPublicationBusy)
                ) =>
        {
            Ok(None)
        }
        Err(error) => Err(Error::Checkpoint(error)),
    }
}

/// Which passes build the browse indexes of a repository.
///
/// An index names one exact state of all refs, so the next push outdates it. Its cost
/// grows with the whole repository, because it names every object. Readers get theirs
/// at once, and all other builds have to be rare in proportion to their cost. The same
/// holds for a build that fails time after time, whoever asks for it.
#[derive(Default)]
pub(crate) struct IndexDemand(Mutex<Demand>);

#[derive(Default)]
struct Demand {
    /// A reader asked since the last pass ended.
    is_asked: bool,
    rests_until: Option<Instant>,
    /// Builds that failed since the last one that did not.
    failures: u32,
}

impl Demand {
    fn rest(&self) -> Option<Duration> {
        let rest = self.rests_until?.saturating_duration_since(Instant::now());
        (!rest.is_zero()).then_some(rest)
    }
}

impl IndexDemand {
    fn lock(&self) -> MutexGuard<'_, Demand> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Have the next pass build indexes, also one that runs already but has not come to
    /// them.
    pub(super) fn ask(&self) {
        self.lock().is_asked = true;
    }

    /// End a pass. A reader that still lacks its index asks again.
    pub(super) fn answered(&self) {
        self.lock().is_asked = false;
    }

    fn is_asked(&self) -> bool {
        self.lock().is_asked
    }

    /// Whether a build has to wait, because the last one took long and no reader asked,
    /// or because it failed.
    pub(super) fn rests(&self) -> bool {
        let demand = self.lock();
        demand.rest().is_some() && (demand.failures > 0 || !demand.is_asked)
    }

    /// How long even a reader has to wait for the next build, if the last one failed.
    pub(crate) fn failure_rest(&self) -> Option<Duration> {
        let demand = self.lock();
        demand.rest().filter(|_| demand.failures > 0)
    }

    /// Record a build that ended.
    pub(super) fn built(&self, work: Duration, has_failed: bool) {
        let mut demand = self.lock();
        let mut rest = work.saturating_mul(INDEX_REST);
        if has_failed {
            // A failure can be over soon. One that lasts, such as an index that
            // outgrew its limit, must not keep this server busy.
            rest = rest.min(FAILURE_REST.saturating_mul(1 << demand.failures.min(16)));
            demand.failures = demand.failures.saturating_add(1);
        } else {
            demand.failures = 0;
        }
        // Without a failure, passes after pushes keep a short distance anyway.
        let is_kept = has_failed || rest > BRANCH_MOVE_INTERVAL;
        demand.rests_until = Instant::now().checked_add(rest).filter(|_| is_kept);
    }
}

pub(crate) struct ProjectionContext {
    pub(crate) repository_id: Uuid,
    pub(crate) client: Option<crate::cells::CellClient>,
    pub(crate) metrics: crate::metrics::Metrics,
    pub(crate) identity: RepositoryIdentity,
    pub(crate) runtime: Arc<RemoteGitRuntime>,
    pub(crate) options: RepositoryOptions,
    pub(crate) probes: crate::repository::BrowseProbes,
    /// Log whose next write supersedes the indexes.
    pub(crate) push_log: Arc<PushLog>,
    pub(crate) demand: Arc<IndexDemand>,
}

impl ProjectionContext {
    /// Whether this pass builds the indexes instead of leaving them to a later one.
    fn is_due(&self) -> bool {
        self.demand.is_asked() || !(self.push_log.is_ahead() || self.demand.rests())
    }
}

/// Bring the browse indexes and the refs in the Repository Cell up to date.
///
/// The refs do not depend on the indexes, and some readers need only them. So they
/// follow also if the build failed, or if it rests after a failure.
/// Returns the source whose complete indexes this proved, if any.
async fn index(
    layout: &StoreLayout<Store>,
    projection: ProjectionContext,
    cancel: &CancellationToken,
) -> Result<Option<SourceIdentity>> {
    // This process's readers see the page now; other replicas within
    // their probe window.
    let published = || projection.probes.invalidate();
    let started = Instant::now();
    let indexed = if projection.demand.rests() {
        Ok(None)
    } else {
        let indexed = crab_remote::browse_indexes::ensure(
            layout,
            &projection.identity,
            Arc::clone(&projection.runtime),
            projection.options,
            CHECKPOINT_BYTES,
            Some(crab_remote::browse_indexes::FirstPage {
                limit: crate::repository::FIRST_PAGE_ENTRIES,
                published: &published,
            }),
            cancel,
        )
        .await;
        projection.demand.built(started.elapsed(), indexed.is_err());
        indexed
    };
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let repository_id = projection.repository_id;
    let reconciled = async {
        if projection.client.is_some() {
            crate::repository::projection::reconcile(layout, projection, cancel).await
        } else if matches!(indexed, Ok(Some(_))) {
            let view = crate::repository::projection::open_view(layout).await?;
            crate::repository::projection::source_identity(&view.git_snapshot()?).map(Some)
        } else {
            Ok(None)
        }
    }
    .await;
    let indexed = indexed?;
    match reconciled {
        Ok(Some(source))
            if indexed.as_ref().is_some_and(|indexes| {
                // Lease contention and superseded publication are benign, but
                // cannot prove this exact complete source was verified.
                indexes.state_digest() == source.journal_state_digest
                    && Some(indexes.commit_graph_hash()) == source.commit_graph_hash.as_deref()
                    && indexes.path_state_hash() == source.path_state_hash.as_deref()
            }) =>
        {
            Ok(Some(source))
        }
        Ok(_) => Ok(None),
        Err(error) => {
            tracing::warn!(
                repository_id = %repository_id,
                error = ?error,
                "Git projection reconciliation was deferred"
            );
            Ok(None)
        }
    }
}

pub(crate) async fn run(
    layout: StoreLayout<Store>,
    admission: Arc<Semaphore>,
    parent: CancellationToken,
    pass: Pass,
    observer: Option<Box<dyn RootTransitionObserver>>,
    history: Option<Recordable>,
    projection: Option<ProjectionContext>,
) -> Result<Option<SourceIdentity>> {
    let has_projection = projection.is_some();
    let cancel = parent.child_token();
    let mut completed = None;
    // The pass reads several sections and Git objects of every new leaf. Read
    // a small leaf once instead of paying for a range request each time.
    let layout = StoreLayout::with_global_prefix(
        layout.store().clone().with_capsule_read_ahead(),
        layout.repo_prefix().to_owned(),
        layout.global_prefix().to_owned(),
    );
    let operation = async {
        let _permit = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Error::Cancelled),
            permit = admission.acquire_owned() => permit.map_err(|_| Error::Cancelled)?,
        };
        let publisher = Publisher {
            observer: observer.as_deref(),
            history: history.as_ref().map(Recordable::history),
            // Nodes open checkpoints for all clients of a managed repository.
            answers_reads: true,
        };
        let checkpoint = publish(&layout, pass, &cancel, publisher).await?;
        if checkpoint.is_some_and(|checkpoint| checkpoint.published)
            && let Some(history) = history
        {
            history.recorded();
        }
        if checkpoint.is_some()
            && !cancel.is_cancelled()
            && let Some(projection) = projection.filter(ProjectionContext::is_due)
        {
            let demand = Arc::clone(&projection.demand);
            let indexed = index(&layout, projection, &cancel).await;
            demand.answered();
            completed = indexed?;
        }
        Ok(())
    };
    await_pass(
        operation,
        cancel.clone(),
        &parent,
        has_projection,
        PASS_BUDGET,
        pass,
    )
    .await?;
    Ok(completed)
}

async fn await_pass<F>(
    operation: F,
    cancel: CancellationToken,
    parent: &CancellationToken,
    has_projection: bool,
    catalog_budget: Duration,
    pass: Pass,
) -> Result<()>
where
    F: Future<Output = Result<()>>,
{
    tokio::pin!(operation);
    if has_projection {
        // The browse indexes of a large repository can take longer than a short
        // wall-clock budget. Cancelling their build would repeat most of its
        // origin reads on every retry. Shutdown still cancels the child token
        // and awaits cleanup before returning.
        return tokio::select! {
            result = &mut operation => result,
            () = parent.cancelled() => {
                cancel.cancel();
                operation.await
            }
        };
    }
    tokio::select! {
        result = &mut operation => result,
        () = tokio::time::sleep(catalog_budget) => {
            // Cancellation is cooperative; dropping publication here would leak
            // catalog handles or release admission while writes are still running.
            cancel.cancel();
            finish_budgeted_pass(operation.await, parent.is_cancelled(), pass)
        }
    }
}

fn finish_budgeted_pass(result: Result<()>, parent_cancelled: bool, pass: Pass) -> Result<()> {
    match result {
        Err(Error::Cancelled)
            if !parent_cancelled && matches!(pass, Pass::BackgroundMaintenance) =>
        {
            Ok(())
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_billing_publication_defers_only_background_checkpointing() {
        let busy = || {
            Err(CheckpointError::Write(
                crab_write::WriteError::PublicationAuthority(Box::new(
                    crate::billing::Error::RootPublicationBusy,
                )),
            ))
        };
        assert!(matches!(
            finish_checkpoint(busy(), Pass::BackgroundMaintenance),
            Ok(None)
        ));
        assert!(matches!(
            finish_checkpoint(busy(), Pass::ForegroundCheckpoint(1)),
            Err(Error::Checkpoint(_))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn an_index_build_rests_in_proportion_to_its_work_until_a_reader_asks() {
        let work = Duration::from_secs(10);
        let demand = IndexDemand::default();
        let mut rests = vec![demand.rests()];
        demand.built(work, false);
        rests.push(demand.rests());
        demand.ask();
        rests.push(demand.rests());
        demand.built(work, false);
        demand.answered();
        tokio::time::advance(work * (INDEX_REST - 1)).await;
        rests.push(demand.rests());
        tokio::time::advance(work).await;
        rests.push(demand.rests());
        assert_eq!(rests, [false, true, false, true, false]);
    }

    #[test]
    fn the_time_between_branch_moves_is_rest_enough_for_a_short_index_build() {
        let demand = IndexDemand::default();
        demand.built(BRANCH_MOVE_INTERVAL / INDEX_REST, false);
        assert!(!demand.rests());
    }

    #[tokio::test(start_paused = true)]
    async fn an_index_build_that_keeps_failing_rests_longer_each_time() {
        let work = Duration::from_secs(10);
        let demand = IndexDemand::default();
        let mut rests = Vec::new();
        for has_failed in [true, true, true, true, false, true] {
            demand.built(work, has_failed);
            rests.push(demand.failure_rest().map(|rest| rest.as_secs()));
        }
        // It never rests longer than after a success.
        let expected = [Some(30), Some(60), Some(120), Some(200), None, Some(30)];
        assert_eq!(rests, expected);
    }

    #[test]
    fn a_reader_cannot_wake_an_index_build_that_just_failed() {
        let demand = IndexDemand::default();
        demand.built(Duration::from_secs(1), true);
        demand.ask();
        assert!(demand.rests());
    }

    #[test]
    fn budget_cancellation_is_retryable_but_parent_cancellation_is_terminal() {
        assert!(
            finish_budgeted_pass(Err(Error::Cancelled), false, Pass::BackgroundMaintenance).is_ok()
        );
        assert!(matches!(
            finish_budgeted_pass(Err(Error::Cancelled), true, Pass::BackgroundMaintenance),
            Err(Error::Cancelled)
        ));
        assert!(matches!(
            finish_budgeted_pass(Err(Error::Cancelled), false, Pass::ForegroundCheckpoint(1)),
            Err(Error::Cancelled)
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn projection_pass_is_not_cut_off_by_catalog_budget() {
        let parent = CancellationToken::new();
        let result = tokio::time::timeout(
            Duration::from_millis(100),
            await_pass(
                async {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Ok(())
                },
                parent.child_token(),
                &parent,
                true,
                Duration::from_millis(1),
                Pass::BackgroundMaintenance,
            ),
        )
        .await;
        assert!(matches!(result, Ok(Ok(()))));
    }
}
