//! Repository-wide serialization for destructive maintenance operations.

use std::time::Duration;

use crab_coordination::{GcFenceHeartbeat, GcFenceLease, PushLock};
use tokio_util::sync::CancellationToken;

use crate::coordination::heartbeat::LockHeartbeat;
use crate::core::error::{CrabError, Result, check_cancelled};
use crate::storage::store::Store;

const MAINTENANCE_LOCK_TTL: Duration = Duration::from_mins(5);
const GC_FENCE_TTL: Duration = crab_coordination::DEFAULT_GC_FENCE_TTL;
const GC_RUN_FENCE_TTL: Duration = Duration::from_secs(60);

/// Renewable exclusive fence for one repo or bucket GC domain.
pub(crate) struct GcSweepLease {
    fence: GcFenceLease,
    epoch: crab_coordination::GcWriterEpoch,
    heartbeat: GcFenceHeartbeat,
}

/// Renewable shared admission for bucket-global administrative writers such
/// as ref-registry repair. These operations have no single repository domain.
pub(crate) struct GcGlobalWriterLease {
    fence: GcFenceLease,
    heartbeat: GcFenceHeartbeat,
}

impl GcGlobalWriterLease {
    pub(crate) async fn acquire(
        store: &Store,
        domain: &str,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        check_cancelled(cancel)?;
        let fence = GcFenceLease::acquire_writer(store.inner(), domain, GC_FENCE_TTL)
            .await
            .map_err(CrabError::from)?;
        let heartbeat = GcFenceHeartbeat::spawn(&fence, cancel.clone(), GC_FENCE_TTL / 3);
        Ok(Self { fence, heartbeat })
    }

    pub(crate) async fn release(self) -> Result<()> {
        self.heartbeat.stop().await;
        self.fence.release().await.map_err(CrabError::from)
    }
}

/// Renewable repository admission, with shared storage protected for Xet writes.
pub(crate) struct GcWriterLeases {
    global: Option<GcFenceLeaseWithHeartbeat>,
    repo: GcFenceLeaseWithHeartbeat,
    operation_cancel: CancellationToken,
}

impl GcWriterLeases {
    /// Acquire global content and repository admission together, or neither.
    pub(crate) async fn acquire(
        store: &Store,
        global_domain: &str,
        repo_domain: &str,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        check_cancelled(cancel)?;
        let [global, repo] = GcFenceLease::acquire_writers(
            store.inner(),
            [global_domain, repo_domain],
            GC_FENCE_TTL,
        )
        .await
        .map_err(CrabError::from)?;
        Ok(Self::renewing(Some(global), repo, cancel))
    }

    /// A plain ref update can race cutover but never uploads shared content.
    pub(crate) async fn acquire_git(
        store: &Store,
        global_domain: &str,
        repo_domain: &str,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        check_cancelled(cancel)?;
        let repo = GcFenceLease::acquire_git_writer(
            store.inner(),
            global_domain,
            repo_domain,
            GC_FENCE_TTL,
        )
        .await?;
        Ok(Self::renewing(None, repo, cancel))
    }

    fn renewing(
        global: Option<GcFenceLease>,
        repo: GcFenceLease,
        cancel: &CancellationToken,
    ) -> Self {
        let renewing = |lease: GcFenceLease| GcFenceLeaseWithHeartbeat {
            heartbeat: GcFenceHeartbeat::spawn(&lease, cancel.clone(), GC_FENCE_TTL / 3),
            lease,
        };
        Self {
            global: global.map(renewing),
            repo: renewing(repo),
            operation_cancel: cancel.clone(),
        }
    }

    /// Drain cooperative work before releasing GC admission.
    ///
    /// Work must check its cancellation token before starting publication. Once
    /// started, storage requests must finish before cleanup, including on loss.
    pub(crate) async fn run<T>(
        self,
        operation: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        let result = async {
            check_cancelled(&self.operation_cancel)?;
            operation.await
        }
        .await;
        let release = self.release().await;
        match (result, release) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) | (Ok(_), Err(error)) => Err(error),
        }
    }

    /// Stop heartbeats and release all admissions.
    pub(crate) async fn release(self) -> Result<()> {
        self.release_with(false).await
    }

    /// Release after a committed publication rooted every object this writer uploaded.
    ///
    /// This skips the backend-clock check that keeps an expired claim
    /// quarantined, so error and cancellation paths must use [`Self::release`].
    pub(crate) async fn release_committed(self) -> Result<()> {
        self.release_with(true).await
    }

    async fn release_with(self, committed: bool) -> Result<()> {
        let cancelled = self.operation_cancel.is_cancelled();
        let global = async {
            match self.global {
                Some(lease) => lease.release(committed).await,
                None => Ok(()),
            }
        };
        let (repo_result, global_result) = tokio::join!(self.repo.release(committed), global);
        repo_result?;
        global_result?;
        if cancelled {
            return Err(CrabError::Cancelled);
        }
        Ok(())
    }
}

struct GcFenceLeaseWithHeartbeat {
    lease: GcFenceLease,
    heartbeat: GcFenceHeartbeat,
}

impl GcFenceLeaseWithHeartbeat {
    async fn release(self, committed: bool) -> Result<()> {
        self.heartbeat.stop().await;
        let released = if committed {
            self.lease.release_committed_writer().await
        } else {
            self.lease.release().await
        };
        released.map_err(CrabError::from)
    }
}

impl GcSweepLease {
    /// Acquire an exclusive sweep fence and renew it until release.
    pub(crate) async fn acquire(
        store: &Store,
        domain: &str,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        check_cancelled(cancel)?;
        let fence = GcFenceLease::acquire_sweep(store.inner(), domain, GC_FENCE_TTL)
            .await
            .map_err(CrabError::from)?;
        let epoch = fence.writer_epoch().map_err(CrabError::from)?;
        let heartbeat = GcFenceHeartbeat::spawn(&fence, cancel.clone(), GC_FENCE_TTL / 3);
        Ok(Self {
            fence,
            heartbeat,
            epoch,
        })
    }

    /// Acquire a sweep that can reclaim only this GC run's expired incarnation.
    pub(crate) async fn acquire_for_run(
        store: &Store,
        domain: &str,
        run_id: &str,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        check_cancelled(cancel)?;
        let holder = format!("gc-run-{run_id}");
        let fence =
            GcFenceLease::acquire_resumable_sweep(store.inner(), domain, &holder, GC_RUN_FENCE_TTL)
                .await
                .map_err(CrabError::from)?;
        let epoch = fence.writer_epoch().map_err(CrabError::from)?;
        let heartbeat = GcFenceHeartbeat::spawn(&fence, cancel.clone(), GC_RUN_FENCE_TTL / 3);
        Ok(Self {
            fence,
            heartbeat,
            epoch,
        })
    }

    pub(crate) fn fence(&self) -> &GcFenceLease {
        &self.fence
    }

    pub(crate) async fn read_retention_time(&self) -> Result<i64> {
        self.fence
            .read_retention_time()
            .await
            .map_err(CrabError::from)
    }

    /// Stop renewal and release the exclusive fence.
    pub(crate) async fn release(self) -> Result<()> {
        self.heartbeat.stop().await;
        self.fence.release().await.map_err(CrabError::from)
    }

    pub(crate) fn epoch(&self) -> crab_coordination::GcWriterEpoch {
        self.epoch.clone()
    }
}

/// Renewable lease shared by destructive repository maintenance commands.
pub(crate) struct RepositoryMaintenanceLease {
    lock: PushLock,
    heartbeat: LockHeartbeat,
    gc_writer: GcWriterLeases,
}

impl RepositoryMaintenanceLease {
    /// Acquire the repository maintenance lease and the GC writer fence.
    pub async fn acquire(
        store: &Store,
        global_domain: &str,
        prefix: &str,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        check_cancelled(cancel)?;
        let gc_writer = GcWriterLeases::acquire(store, global_domain, prefix, cancel).await?;
        let lock = match PushLock::acquire_internal(
            store.inner(),
            prefix,
            crab_coordination::REPOSITORY_MAINTENANCE_RESOURCE,
            MAINTENANCE_LOCK_TTL,
        )
        .await
        {
            Ok(lock) => lock,
            Err(error) => {
                let _ = gc_writer.release().await;
                return Err(CrabError::from(error));
            }
        };
        let heartbeat = LockHeartbeat::spawn(
            store.clone(),
            lock.path().to_owned(),
            lock.holder().to_owned(),
            lock.ttl(),
            lock.ttl() / 3,
            cancel.clone(),
        );
        Ok(Self {
            lock,
            heartbeat,
            gc_writer,
        })
    }

    /// Stop renewal and release the holder-checked lease.
    pub async fn release(self) -> Result<()> {
        self.heartbeat.stop().await;
        let lock_result = self.lock.release().await.map_err(CrabError::from);
        let gc_result = self.gc_writer.release().await;
        match lock_result {
            Err(error) => Err(error),
            Ok(()) => gc_result,
        }
    }
}
