use std::time::{Duration, SystemTime};

use crab_coordination::{CoordinationError, DEFAULT_GC_FENCE_TTL, GcFenceHeartbeat, GcFenceLease};
use crab_metadata::capsule_protocol::load_root;
use crab_remote::repository_gc;
use crab_storage::StorageError;
use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar};
use tokio_util::sync::CancellationToken;

use crate::{
    app,
    cells::repository::git_publication::BillingPosition,
    repository::{Repository, settings},
    server::Server,
};

use super::{Billing, Error, UPLOAD_GRACE_SECONDS, object_path, placement};
use crate::billing::{
    assets::matches_placement,
    capacity::{self, Release},
};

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
            Duration::from_secs(2 * UPLOAD_GRACE_SECONDS as u64),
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
        let generation = placement(repository)?;
        let due: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM crab_billing_lfs_upload_protection
              WHERE repository=$1 AND placement_generation=$2
                AND protected_at <= statement_timestamp() - $3::bigint * interval '1 second'
                AND expiry_retry_at <= statement_timestamp())",
        )
        .bind(repository.id)
        .bind(generation)
        .bind(UPLOAD_GRACE_SECONDS)
        .fetch_one(&self.pool)
        .await?;
        if !due {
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
        let generation = placement(repository)?;
        let candidates: Vec<(String, i64, bool)> = query_as(include_str!("upload_expiry.sql"))
            .bind(repository.id)
            .bind(generation)
            .bind(UPLOAD_GRACE_SECONDS)
            .bind(&catalog.root().provider_namespace)
            .bind(layout.repo_prefix())
            .bind(repository.owning_organization())
            .bind(i64::from(repository.ownership_epoch))
            .bind(snapshot.record().digest())
            .bind(sequence)
            .fetch_all(&self.pool)
            .await?;
        if candidates.is_empty() || cancel.is_cancelled() {
            return Ok(());
        }
        let provider_time = lease
            .read_retention_time()
            .await
            .map_err(Error::HistoryCleanupLease)?;
        let provider_seconds = u64::try_from(provider_time).map_err(|_| Error::Reconcile)?;
        let cutoff = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(provider_seconds) + age_advance)
            .and_then(|now| now.checked_sub(Duration::from_secs(UPLOAD_GRACE_SECONDS as u64)))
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
                let retry = query(
                    "UPDATE crab_billing_lfs_upload_protection
                    SET expiry_retry_at=statement_timestamp() + interval '10 minutes'
                    WHERE repository=$1 AND placement_generation=$2 AND object_key=$3
                      AND (EXTRACT(EPOCH FROM protected_at)*1000000)::bigint=$4",
                )
                .bind(repository.id)
                .bind(generation)
                .bind(&key)
                .bind(protected_at)
                .execute(&self.pool)
                .await?;
                if retry.rows_affected() == 0 {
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
            let mut tx = self.pool.begin().await?;
            let removed = query(
                "DELETE FROM crab_billing_lfs_upload_protection
                WHERE repository=$1 AND placement_generation=$2 AND object_key=$3
                  AND (EXTRACT(EPOCH FROM protected_at)*1000000)::bigint=$4",
            )
            .bind(repository.id)
            .bind(generation)
            .bind(&key)
            .bind(protected_at)
            .execute(&mut *tx)
            .await?;
            if !linked && removed.rows_affected() == 1 {
                capacity::release(&mut tx, repository, Release::Collected(&[key])).await?;
            }
            tx.commit().await?;
        }
        Ok(())
    }
}
