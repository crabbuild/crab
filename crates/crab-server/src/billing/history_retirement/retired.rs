use crab_read::ReadError;
use crab_storage::{StorageError, content_hash_from_path};
use futures_util::TryStreamExt;
use object_store::ObjectMeta;
use sqlx_core::query_as::query_as;
use tokio_util::sync::CancellationToken;

use super::{Billing, Error, Repository};
use crate::billing::{
    lfs::{UPLOAD_GRACE_SECONDS, object_path},
    root_transitions::placement,
};

type Retired = (
    String,
    String,
    i64,
    Option<String>,
    Option<String>,
    i64,
    bool,
);

#[derive(Default)]
pub(super) struct Candidates {
    pub(super) lfs: Vec<ObjectMeta>,
    pub(super) xet_claims: Vec<String>,
    pub(super) deferred: bool,
}

impl Billing {
    pub(super) async fn retired_candidates(
        &self,
        repository: &Repository,
        job: &str,
        cutoff_ms: i64,
        cancel: &CancellationToken,
    ) -> Result<Candidates, Error> {
        let layout = &repository.layout;
        let mut retired = query_as::<_, Retired>(include_str!("retired.sql"))
            .bind(repository.id)
            .bind(placement(repository)?)
            .bind(job)
            .bind(repository.owning_organization().ok_or(Error::Reconcile)?)
            .bind(i64::from(repository.ownership_epoch))
            .bind(UPLOAD_GRACE_SECONDS)
            .fetch(&self.pool);
        let mut candidates = Candidates::default();
        while let Some((family, key, size, etag, version, modified, upload)) = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ReadError::Cancelled.into()),
            item = retired.try_next() => item?,
        } {
            // Only the repository claim can expire here. Global content must
            // never enter the repository-local provider deletion plan.
            if family == "xet" {
                let path = content_hash_from_path(&key, "shards")
                    .map(|hash| layout.shard_path(hash))
                    .or_else(|| {
                        content_hash_from_path(&key, "xorbs").map(|hash| layout.xorb_path(hash))
                    })
                    .ok_or(Error::Reconcile)?;
                if path.as_ref() != key {
                    return Err(Error::Reconcile);
                }
                if modified >= cutoff_ms {
                    candidates.deferred = true;
                } else {
                    candidates.xet_claims.push(key);
                }
                continue;
            }
            let path = object_path(repository, &key)?;
            let size = u64::try_from(size).map_err(|_| Error::Reconcile)?;
            if etag.is_none() && version.is_none() {
                return Err(Error::Reconcile);
            }
            let origin = match layout.store().head(&path).await {
                Ok(origin) => origin,
                Err(StorageError::NotFound { .. }) => continue,
                Err(error) => return Err(Error::AssetStorage(error)),
            };
            // Reclamation follows the exact incarnation captured by billing.
            // A repaired or newly uploaded incarnation is a different candidate.
            if origin.size != size
                || origin.last_modified.timestamp_millis() != modified
                || etag
                    .as_ref()
                    .is_some_and(|etag| origin.e_tag.as_ref() != Some(etag))
                || version
                    .as_ref()
                    .is_some_and(|version| origin.version.as_ref() != Some(version))
            {
                continue;
            }
            if upload || modified >= cutoff_ms {
                candidates.deferred = true;
            } else {
                candidates.lfs.push(origin);
            }
        }
        Ok(candidates)
    }
}
