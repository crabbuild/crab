use crate::cells::billing::inventory::Range;
use crate::cells::billing::payload::{Linked, Page, View};
use crab_read::ReadError;
use crab_storage::{StorageError, content_hash_from_path};
use object_store::ObjectMeta;
use tokio_util::sync::CancellationToken;

use super::{Billing, Error, Repository};
use crate::billing::{lfs::object_path, root_transitions::placement};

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
        use crate::cells::billing::history::{Find, Lookup};
        let prior = self
            .read::<Lookup>((repository.id, Find::Before(job.to_owned())))
            .await?
            .filter(|r| r.reclamation.is_some())
            .ok_or(Error::Reconcile)?
            .job;
        if prior.placement != placement(repository)? {
            return Err(Error::Reconcile);
        }
        let mut candidates = Candidates::default();
        let scope = crate::billing::capacity::target(repository)?;
        let mut xet = Vec::new();
        let Some(current) = self.live_inventory(scope).await? else {
            return Ok(candidates);
        };
        if current.git.as_ref().is_none_or(|g| g.completed.is_none()) {
            return Ok(candidates);
        }
        let prior_scope = crate::cells::billing::physical::Target {
            organization: prior.organization,
            epoch: prior.epoch,
            ..scope
        };
        let Some(g) = self
            .header(prior_scope, &current.provider, &current.prefix)
            .await?
            .and_then(|h| h.git)
        else {
            return Ok(candidates);
        };
        let baseline = g.id;
        let through = g.projected.ok_or(Error::Reconcile)?.step;
        let later = self
            .inventories(Range::Repository(repository.id))
            .await?
            .into_iter()
            .filter(|h| {
                h.scope.epoch > prior.epoch
                    && h.scope.generation == scope.generation
                    && h.provider == current.provider
                    && h.prefix == current.prefix
            })
            .filter_map(|h| h.git.map(|g| g.id));
        let step = self
            .read::<crate::cells::billing::payload::AppliedRoot>((baseline, prior.retired, through))
            .await?
            .ok_or(Error::Reconcile)?;
        let mut scopes: Vec<_> = later.map(|id| (id, -1)).collect();
        scopes.push((baseline, step));
        let mut cursor = None;
        loop {
            if cancel.is_cancelled() {
                return Err(ReadError::Cancelled.into());
            }
            let page = self
                .read::<Page>((baseline, View::Retired(step), cursor))
                .await?;
            let Some(last) = page.last() else { break };
            cursor = Some((last.object_key.clone(), last.opened));
            let keys = page.iter().map(|o| o.object_key.clone()).collect();
            let linked = self.read::<Linked>((scopes.clone(), keys)).await?;
            for row in page {
                if cancel.is_cancelled() {
                    return Err(ReadError::Cancelled.into());
                }
                let key = row.object_key;
                if linked.binary_search(&key).is_ok() {
                    continue;
                }
                let m = row.metadata;
                let (family, size, etag, version, modified) =
                    (m.family, m.encoded, m.etag, m.version, m.modified_ms);
                if !matches!(family.as_str(), "lfs" | "xet") {
                    continue;
                }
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
