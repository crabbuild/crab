//! Durable admission for staged Xet objects.

use std::{future::Future, time::Duration};

use axum::{body::Bytes, http::StatusCode};
use crab_coordination::{CoordinationError, PushLockAcquireContext, RenewingPushLock};
use crab_storage::{ETag, StorageError};
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::{Staging, now};
use crate::huggingface::HubError;

pub(super) const QUOTA_OBJECT: &str = "quota";
const QUOTA_LOCK: &str = "hub-staging-quota";
const QUOTA_BYTES: u64 = 1024 * 1024 * 1024 * 1024;
const QUOTA_OBJECTS: u64 = 262_144;
// A surviving replica can reclaim an abruptly stopped writer within one
// admission attempt. Long batches renew the lease while they hold it.
const LEASE_TTL: Duration = Duration::from_secs(20);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
// Keep an upper bound after a lost write reply. The foreground batch is
// bounded to five minutes, and maintenance waits before counting absence.
const UNCERTAIN_WRITE_GRACE_SECONDS: u64 = 60 * 60;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Usage {
    bytes: u64,
    objects: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reconcile_after: Option<u64>,
}

impl Usage {
    pub(super) fn record(&mut self, bytes: u64) {
        self.bytes = self.bytes.saturating_add(bytes);
        self.objects = self.objects.saturating_add(1);
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("the repository staging quota is full")]
    Full,
    #[error("staging coordination is unavailable")]
    Coordination(#[from] CoordinationError),
    #[error("staging storage failed")]
    Storage(#[from] StorageError),
    #[error("the quota record is invalid")]
    Record(#[from] serde_json::Error),
    #[error("staging work was interrupted")]
    Interrupted,
}

impl From<Error> for HubError {
    fn from(error: Error) -> Self {
        match error {
            Error::Full => Self::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "This repository's Xet staging quota is full",
            ),
            Error::Interrupted | Error::Coordination(CoordinationError::PushLockHeld { .. }) => {
                Self::unavailable()
            }
            Error::Storage(error) => Self::storage(error),
            other => {
                tracing::warn!(error = ?other, "Hugging Face staging quota failed");
                Self::unavailable()
            }
        }
    }
}

impl Staging {
    pub(super) async fn usage(&self) -> Result<Option<(Usage, ETag)>, Error> {
        let path = Path::from(format!("{}/{QUOTA_OBJECT}", self.prefix));
        match self.store.get_with_etag_bounded(&path, 1024).await {
            Ok((bytes, tag)) => Ok(Some((serde_json::from_slice(&bytes)?, tag))),
            Err(StorageError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn save_usage(
        &self,
        usage: Usage,
        expected: Option<ETag>,
    ) -> Result<ETag, Error> {
        let path = Path::from(format!("{}/{QUOTA_OBJECT}", self.prefix));
        let bytes = Bytes::from(serde_json::to_vec(&usage)?);
        Ok(match expected {
            Some(tag) => self.store.update(&path, bytes, tag).await?,
            None => self.store.create_strict_with_etag(&path, bytes).await?,
        })
    }

    async fn read_usage(&self, cancel: &CancellationToken) -> Result<(Usage, Option<ETag>), Error> {
        if let Some((usage, tag)) = self.usage().await? {
            return Ok((usage, Some(tag)));
        }
        // Existing deployments can already have objects under this UUID.
        let mut usage = Usage::default();
        let mut entries = self.store.list_stream(&Path::from(self.prefix.as_str()));
        while let Some(object) = entries.try_next().await? {
            active(cancel)?;
            if self.retention(&object.location).is_some() {
                usage.record(object.size);
            }
        }
        Ok((usage, None))
    }

    pub(super) async fn housekeeping_lease(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Option<RenewingPushLock>, Error> {
        active(cancel)?;
        let mut locks = PushLockAcquireContext::new(self.store.inner().clone());
        match locks
            .try_acquire_internal(&self.lock_prefix, QUOTA_LOCK, LEASE_TTL)
            .await
        {
            Ok(lock) => Ok(Some(RenewingPushLock::start(lock, cancel))),
            Err(CoordinationError::PushLockHeld { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn put_staged(
        &self,
        objects: Vec<(Path, Bytes)>,
        cancel: &CancellationToken,
        authorize: impl Future<Output = Result<(), HubError>> + Send,
    ) -> Result<bool, HubError> {
        self.put_with_limit(objects, cancel, QUOTA_BYTES, QUOTA_OBJECTS, authorize)
            .await
    }

    async fn put_with_limit(
        &self,
        objects: Vec<(Path, Bytes)>,
        cancel: &CancellationToken,
        max_bytes: u64,
        max_objects: u64,
        authorize: impl Future<Output = Result<(), HubError>> + Send,
    ) -> Result<bool, HubError> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let cancel = cancel.child_token();
        let lease = loop {
            if let Some(lease) = self.housekeeping_lease(&cancel).await? {
                break lease;
            }
            tokio::select! {
                () = cancel.cancelled() => return Err(Error::Interrupted.into()),
                () = tokio::time::sleep_until(deadline) => return Err(Error::Interrupted.into()),
                () = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        };
        let result = match tokio::time::timeout(
            WRITE_TIMEOUT,
            self.store_staged(objects, &cancel, max_bytes, max_objects, authorize),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(Error::Interrupted.into()),
        };
        lease.release().await;
        result
    }

    async fn store_staged(
        &self,
        objects: Vec<(Path, Bytes)>,
        cancel: &CancellationToken,
        max_bytes: u64,
        max_objects: u64,
        authorize: impl Future<Output = Result<(), HubError>> + Send,
    ) -> Result<bool, HubError> {
        let (mut usage, mut tag) = self.read_usage(cancel).await?;
        let counts = stream::iter(
            objects
                .iter()
                .map(|(path, bytes): &(Path, Bytes)| async move {
                    active(cancel)?;
                    match self.store.head(path).await {
                        Ok(_) => Ok(None),
                        Err(StorageError::NotFound { .. }) => Ok(Some(bytes.len() as u64)),
                        Err(error) => Err(Error::from(error)),
                    }
                }),
        )
        .buffer_unordered(16)
        .boxed();
        let added = counts
            .try_fold(Usage::default(), |mut usage, size| async move {
                if let Some(size) = size {
                    usage.record(size);
                }
                Ok(usage)
            })
            .await?;
        authorize.await?;
        active(cancel)?;
        let previously_uncertain = usage.reconcile_after;
        if added.objects > 0 {
            usage.bytes = usage.bytes.saturating_add(added.bytes);
            usage.objects = usage.objects.saturating_add(added.objects);
            if usage.bytes > max_bytes || usage.objects > max_objects {
                tracing::debug!(
                    projected_bytes = usage.bytes,
                    projected_objects = usage.objects,
                    max_bytes,
                    max_objects,
                    "Hub staging quota rejected an upload"
                );
                return Err(Error::Full.into());
            }
            let uncertain_until = now().saturating_add(UNCERTAIN_WRITE_GRACE_SECONDS);
            usage.reconcile_after = Some(
                previously_uncertain.map_or(uncertain_until, |until| until.max(uncertain_until)),
            );
            active(cancel)?;
            // Reserve before uploading so a dropped response or dead owner
            // can leave an overcount, but never admit uncharged objects.
            tag = Some(self.save_usage(usage, tag).await?);
        }
        let mut objects = objects.into_iter();
        let Some((path, bytes)) = objects.next() else {
            return Ok(false);
        };
        active(cancel)?;
        // The index must never point at a shard the store has yet to publish.
        let first_created = self
            .store
            .put_if_absent(&path, bytes)
            .await
            .map_err(HubError::storage)?;
        stream::iter(objects.map(|(path, bytes)| async move {
            active(cancel)?;
            self.store.put_if_absent(&path, bytes).await?;
            Ok::<_, Error>(())
        }))
        .buffer_unordered(16)
        .boxed()
        .try_for_each(|()| async { Ok(()) })
        .await?;
        if usage.reconcile_after != previously_uncertain {
            active(cancel)?;
            usage.reconcile_after = previously_uncertain;
            self.save_usage(usage, tag).await?;
        }
        tracing::debug!(
            staged_bytes = usage.bytes,
            staged_objects = usage.objects,
            added_bytes = added.bytes,
            added_objects = added.objects,
            "Hub staging usage"
        );
        Ok(first_created)
    }
}

fn active(cancel: &CancellationToken) -> Result<(), Error> {
    if cancel.is_cancelled() {
        return Err(Error::Interrupted);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{future::ready, sync::Arc};

    use crab_storage::Store;
    use uuid::Uuid;

    use super::*;
    use crate::storage_root::StorageRoot;

    #[tokio::test]
    async fn replicas_share_quota_and_deduplicated_retries_keep_their_charge() {
        let root = StorageRoot::memory(
            Store::new(Arc::new(object_store::memory::InMemory::new())),
            "hub-quota",
        );
        let repository = Uuid::now_v7();
        let first = Staging::for_repository(&root, repository);
        let second = Staging::for_repository(&root, repository);
        let other = Staging::for_repository(&root, Uuid::now_v7());
        let cancel = CancellationToken::new();
        let bytes = Bytes::from_static(b"data");
        let one = vec![(first.path("xorbs", "one"), bytes.clone())];
        let two = vec![(second.path("xorbs", "two"), bytes.clone())];
        let (left, right) = tokio::join!(
            first.put_with_limit(one.clone(), &cancel, 4, 2, ready(Ok(()))),
            second.put_with_limit(two.clone(), &cancel, 4, 2, ready(Ok(()))),
        );
        let (winner, rejected) = if left.is_ok() {
            (one, right.unwrap_err())
        } else {
            assert!(right.unwrap());
            (two, left.unwrap_err())
        };
        assert_eq!(rejected.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(
            !second
                .put_with_limit(winner, &cancel, 4, 2, ready(Ok(())))
                .await
                .unwrap()
        );
        let (usage, _) = second.usage().await.unwrap().unwrap();
        assert_eq!(
            usage,
            Usage {
                bytes: 4,
                objects: 1,
                reconcile_after: None
            }
        );
        assert!(
            other
                .put_with_limit(
                    vec![(other.path("xorbs", "one"), bytes)],
                    &cancel,
                    4,
                    2,
                    ready(Ok(())),
                )
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn existing_objects_and_empty_indexes_count_against_the_quota() {
        let root = StorageRoot::memory(
            Store::new(Arc::new(object_store::memory::InMemory::new())),
            "hub-quota",
        );
        let staging = Staging::for_repository(&root, Uuid::now_v7());
        let cancel = CancellationToken::new();
        staging
            .store
            .put(
                &staging.path("xorbs", "existing"),
                Bytes::from_static(b"data"),
            )
            .await
            .unwrap();
        let files = vec![
            (staging.path("files", "a/shard"), Bytes::new()),
            (staging.path("files", "b/shard"), Bytes::new()),
        ];
        let error = staging
            .put_with_limit(files.clone(), &cancel, 4, 2, ready(Ok(())))
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(staging.usage().await.unwrap().is_none());
        assert!(
            staging
                .put_with_limit(files, &cancel, 4, 3, ready(Ok(())))
                .await
                .unwrap()
        );
        let (usage, _) = staging.usage().await.unwrap().unwrap();
        assert_eq!(
            usage,
            Usage {
                bytes: 4,
                objects: 3,
                reconcile_after: None
            }
        );
    }
}
