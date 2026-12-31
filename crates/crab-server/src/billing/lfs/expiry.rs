use crate::cells::billing::inventory::Range;
use std::time::{Duration, SystemTime};

use crab_coordination::{CoordinationError, DEFAULT_GC_FENCE_TTL, GcFenceHeartbeat, GcFenceLease};
use crab_metadata::capsule_protocol::load_root;
use crab_remote::repository_gc;
use crab_storage::StorageError;
use tokio_util::sync::CancellationToken;

use crate::{
    app,
    cells::repository::git_publication::BillingPosition,
    repository::{Repository, settings},
    server::Server,
};

use super::{Billing, Error, object_path, target};
use crate::billing::assets::matches_placement;
use crate::billing::write;
use crate::cells::billing::lfs::{Due, Expire, GRACE_SECONDS, Step};

impl Billing {
    pub(in crate::billing) async fn expire_unlinked_lfs(
        &self,
        server: &Server,
        repository: &Repository,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        self.expire_unlinked_lfs_at(server, repository, cancel, Duration::ZERO)
            .await
    }

    #[cfg(test)]
    pub(in crate::billing) async fn expire_aged_lfs_fixture(
        &self,
        server: &Server,
        repository: &Repository,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        self.expire_unlinked_lfs_at(
            server,
            repository,
            cancel,
            Duration::from_secs(2 * GRACE_SECONDS as u64),
        )
        .await
    }

    async fn expire_unlinked_lfs_at(
        &self,
        server: &Server,
        repository: &Repository,
        cancel: &CancellationToken,
        age_advance: Duration,
    ) -> Result<(), Error> {
        if cancel.is_cancelled() {
            return Ok(());
        }
        if self.read::<Due>(target(repository)?).await?.is_empty() {
            return Ok(());
        }
        let layout = &repository.layout;
        let lease = match GcFenceLease::acquire_sweep(
            layout.store().inner(),
            layout.repo_prefix(),
            DEFAULT_GC_FENCE_TTL,
        )
        .await
        {
            Ok(lease) => lease,
            Err(CoordinationError::GcFenceHeld { .. }) => return Ok(()),
            Err(error) => return Err(Error::HistoryCleanupLease(error)),
        };
        let operation = cancel.child_token();
        let heartbeat =
            GcFenceHeartbeat::spawn(&lease, operation.clone(), DEFAULT_GC_FENCE_TTL / 3);
        let admission = &lease;
        let result = settings::with_ownership_lease(server, repository, |ownership| async move {
            let work =
                self.expire_lfs_batch(server, repository, admission, &operation, age_advance);
            tokio::pin!(work);
            tokio::select! {
                result = &mut work => result,
                () = ownership.cancelled() => {
                    operation.cancel();
                    work.await
                }
            }
            .map_err(|error| app::Error::RepositoryBilling(Box::new(error)))
        })
        .await;
        heartbeat.stop().await;
        let released = lease.release().await;
        result.map_err(|error| Error::RootMutation(Box::new(error)))?;
        released.map_err(Error::HistoryCleanupLease)
    }

    async fn expire_lfs_batch(
        &self,
        server: &Server,
        repository: &Repository,
        lease: &GcFenceLease,
        cancel: &CancellationToken,
        age_advance: Duration,
    ) -> Result<(), Error> {
        let catalog = server.catalog().ok_or(Error::Reconcile)?;
        let current = catalog
            .current_repository(repository.id)
            .await
            .map_err(Error::AssetCatalog)?;
        if !matches_placement(&catalog, &current, repository) {
            return Err(Error::Reconcile);
        }
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let Some(sequence) = cells
            .query::<BillingPosition>(repository.id, None, ())
            .await?
            .output
        else {
            return Ok(());
        };
        let layout = &repository.layout;
        let root = || async { load_root(layout).await.map_err(Error::PublicationRecord) };
        let snapshot = root().await?;
        if snapshot.record().root().gc_fence().is_some() {
            return Ok(());
        }
        let scope = target(repository)?;
        let (keys, tokens): (Vec<_>, Vec<_>) = self.read::<Due>(scope).await?.into_iter().unzip();
        if keys.is_empty() {
            return Ok(());
        }
        let Some(current) = self.live_inventory(scope).await? else {
            return Ok(());
        };
        if current.provider != catalog.root().provider_namespace
            || current.prefix != layout.repo_prefix()
            || current
                .git
                .as_ref()
                .and_then(|g| g.projected.as_ref())
                .is_none_or(|p| p.digest != snapshot.record().digest() || p.sequence != sequence)
        {
            return Ok(());
        }
        let baselines = self
            .inventories(Range::Repository(repository.id))
            .await?
            .into_iter()
            .filter(|h| {
                h.scope.generation == scope.generation
                    && h.provider == current.provider
                    && h.prefix == current.prefix
            })
            .filter_map(|h| h.git.map(|g| g.id))
            .collect::<Vec<_>>();
        if baselines.is_empty() || cancel.is_cancelled() {
            return Ok(());
        }
        let scopes = baselines.into_iter().map(|id| (id, -1)).collect();
        let linked = self
            .read::<crate::cells::billing::payload::Linked>((scopes, keys.clone()))
            .await?;
        let candidates = keys.into_iter().zip(tokens).map(|(key, token)| {
            let retained = linked.binary_search(&key).is_ok();
            (key, token, retained)
        });
        let provider_time = lease
            .read_retention_time()
            .await
            .map_err(Error::HistoryCleanupLease)?;
        let provider_seconds = u64::try_from(provider_time).map_err(|_| Error::Reconcile)?;
        let cutoff = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(provider_seconds) + age_advance)
            .and_then(|now| now.checked_sub(Duration::from_secs(GRACE_SECONDS as u64)))
            .ok_or(Error::Reconcile)?;
        let store = layout.store();
        let readers = store
            .list_prefix(&layout.read_retention_prefix())
            .await
            .map_err(Error::AssetStorage)?;
        if !repository_gc::reader_claims(layout, &readers, Some(provider_time))
            .await?
            .is_empty()
            || root().await?.record().digest() != snapshot.record().digest()
        {
            return Ok(());
        }
        for (key, protected_at, linked) in candidates {
            if cancel.is_cancelled() {
                break;
            }
            if !linked {
                // Delay fresh or failed objects before dispatching provider work.
                // A bad claim therefore cannot block the next eligible batch.
                if !write::<Expire>(&self.cells, (scope, key.clone(), protected_at, Step::Defer))
                    .await?
                    .output
                {
                    continue;
                }
                let path = object_path(repository, &key)?;
                match store.head(&path).await {
                    Ok(origin) if SystemTime::from(origin.last_modified) < cutoff => {
                        lease
                            .read_retention_time()
                            .await
                            .map_err(Error::HistoryCleanupLease)?;
                        if cancel.is_cancelled() {
                            break;
                        }
                        // Let a dispatched deletion finish before releasing admission.
                        match repository_gc::revalidate_and_delete(
                            store,
                            &path,
                            origin.size,
                            origin.e_tag.as_deref(),
                            origin.version.as_deref(),
                            Some(cutoff),
                        )
                        .await
                        {
                            Ok(true)
                            | Err(repository_gc::Error::Storage(StorageError::NotFound {
                                ..
                            })) => {}
                            Ok(false) => continue,
                            Err(error) => return Err(error.into()),
                        }
                    }
                    Ok(_) => continue,
                    Err(StorageError::NotFound { .. }) => {}
                    Err(error) => return Err(Error::AssetStorage(error)),
                }
            }
            let step = if linked { Step::Linked } else { Step::Removed };
            write::<Expire>(&self.cells, (scope, key, protected_at, step)).await?;
        }
        Ok(())
    }
}
