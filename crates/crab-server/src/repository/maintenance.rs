use std::{future::Future, sync::Arc, time::Duration};

use crab_remote::checkpoint::{CheckpointError, CheckpointOutcome, Publisher};
use crab_remote_git::{RemoteGitRuntime, RepositoryIdentity, RepositoryOptions};
use crab_storage::{Store, StoreLayout};
use crab_write::capsule_protocol::RootTransitionObserver;
use tokio::sync::Semaphore;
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

pub(crate) struct ProjectionContext {
    pub(crate) repository_id: Uuid,
    pub(crate) client: Option<crate::cells::CellClient>,
    pub(crate) metrics: crate::metrics::Metrics,
    pub(crate) identity: RepositoryIdentity,
    pub(crate) runtime: Arc<RemoteGitRuntime>,
    pub(crate) options: RepositoryOptions,
    pub(crate) probes: crate::repository::BrowseProbes,
    /// Log whose next write supersedes the indexes, unless a reader waits for them.
    pub(crate) push_log: Option<Arc<PushLog>>,
}

impl ProjectionContext {
    fn is_superseded(&self) -> bool {
        self.push_log.as_ref().is_some_and(|log| log.is_ahead())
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
        // An index names one exact state of all refs, and building it costs what the
        // whole repository holds. Leave it to the pass that follows the last push.
        let projection = projection.filter(|projection| !projection.is_superseded());
        if checkpoint.is_some()
            && !cancel.is_cancelled()
            && let Some(projection) = projection
        {
            // This process's readers see the page now; other replicas within
            // their probe window.
            let published = || projection.probes.invalidate();
            let indexed = crab_remote::browse_indexes::ensure(
                &layout,
                &projection.identity,
                Arc::clone(&projection.runtime),
                projection.options,
                CHECKPOINT_BYTES,
                Some(crab_remote::browse_indexes::FirstPage {
                    limit: crate::repository::FIRST_PAGE_ENTRIES,
                    published: &published,
                }),
                &cancel,
            )
            .await;
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let indexed = indexed?;
            let repository_id = projection.repository_id;
            let reconciled = async {
                if projection.client.is_some() {
                    crate::repository::projection::reconcile(&layout, projection, &cancel).await
                } else if indexed.is_some() {
                    let view = crate::repository::projection::open_view(&layout).await?;
                    crate::repository::projection::source_identity(&view.git_snapshot()?).map(Some)
                } else {
                    Ok(None)
                }
            }
            .await;
            match reconciled {
                Ok(Some(source))
                    if indexed.as_ref().is_some_and(|indexes| {
                        // Lease contention and superseded publication are benign, but
                        // cannot prove this exact complete source was verified.
                        indexes.state_digest() == source.journal_state_digest
                            && Some(indexes.commit_graph_hash())
                                == source.commit_graph_hash.as_deref()
                            && indexes.path_state_hash() == source.path_state_hash.as_deref()
                    }) =>
                {
                    completed = Some(source)
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(
                    repository_id = %repository_id,
                    error = ?error,
                    "Git projection reconciliation was deferred"
                ),
            }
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
        // A projection is one immutable rebuild. Cancelling it on a short
        // wall-clock budget discards the staged epoch and makes a large
        // repository restart from the first commit on every retry. Shutdown
        // still cancels the child token and awaits cleanup before returning.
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
