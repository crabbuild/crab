use crab_read::ReadError;
use crab_storage::{StorageError, content_hash_from_path};
use futures_util::TryStreamExt;
use object_store::ObjectMeta;
use sqlx_core::query_as::query_as;
use tokio_util::sync::CancellationToken;

use super::{Billing, Error, Repository};
use crate::billing::{lfs::object_path, root_transitions::placement};

type Retired = (String, String, i64, Option<String>, Option<String>, i64);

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
            .fetch(&self.pool);
        let mut candidates = Candidates::default();
        let scope = crate::billing::capacity::target(repository)?;
        let mut xet = Vec::new();
        while let Some((family, key, size, etag, version, modified)) = tokio::select! {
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
                xet.push((key, size, modified));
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
            if modified >= cutoff_ms {
                candidates.deferred = true;
            } else {
                candidates.lfs.push(origin);
            }
        }
        let origins = std::mem::take(&mut candidates.lfs);
        for page in origins.chunks(128) {
            let keys = page.iter().map(|m| m.location.to_string()).collect();
            let protected = self
                .read::<crate::cells::billing::lfs::Protected>((scope, keys))
                .await?;
            for origin in page {
                if protected.iter().any(|k| k == origin.location.as_ref()) {
                    candidates.deferred = true;
                } else {
                    candidates.lfs.push(origin.clone());
                }
            }
        }
        for page in xet.chunks(128) {
            let keys = page.iter().map(|(key, _, _)| key.clone()).collect();
            let claims = self
                .read::<crate::cells::billing::physical::Held>((scope, keys))
                .await?;
            for (key, size, modified) in page {
                if claims.iter().any(|(k, n)| k == key && n == size) {
                    if *modified >= cutoff_ms {
                        candidates.deferred = true
                    } else {
                        candidates.xet_claims.push(key.clone());
                    }
                }
            }
        }
        Ok(candidates)
    }
}
