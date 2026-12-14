use std::collections::VecDeque;

use crab_storage::StorageError;
use serde::de::DeserializeOwned;
use tokio::sync::Mutex;
use uuid::Uuid;

use super::*;

const PREFIX: &str = "v2/derived/dataset-shards-v1";
const CACHE_BYTES: u64 = 32 * 1024 * 1024;

pub(in crate::api::datasets) struct Cache {
    metrics: crate::metrics::Metrics,
    entries: Mutex<VecDeque<CacheEntry>>,
}

struct CacheEntry {
    repo: Uuid,
    epoch: u32,
    placement: crab_remote_git::RepositoryIdentity,
    key: CacheKey,
    body: Bytes,
}

#[derive(PartialEq)]
pub(super) enum CacheKey {
    Derived([u8; 32], u64),
    Lfs([u8; 32], u64, std::ops::Range<u64>),
}

impl Cache {
    pub(in crate::api::datasets) fn new(metrics: crate::metrics::Metrics) -> Self {
        Self {
            metrics,
            entries: Default::default(),
        }
    }

    fn store(&self, repo: &Repository) -> crab_storage::Store {
        self.metrics.datasets().index.observe(&repo.store)
    }

    #[cfg(test)]
    pub(in crate::api::datasets) async fn evict_for_qualification(&self) {
        self.entries.lock().await.clear();
    }

    pub(in crate::api::datasets) async fn read(
        &self,
        repo: &Repository,
        artifact: &Artifact,
        maximum: u64,
    ) -> Result<Bytes, Error> {
        if artifact.bytes == 0 || artifact.bytes > maximum {
            return Err(Error::Invalid);
        }
        let key = CacheKey::Derived(artifact.digest, artifact.bytes);
        if let Some(body) = self.cached(repo, &key).await {
            return Ok(body);
        }
        let path = object_path(repo, artifact);
        let body = self
            .store(repo)
            .get_immutable_bounded(&path, artifact.bytes)
            .await?;
        if body.len() as u64 != artifact.bytes || blake3::hash(&body).as_bytes() != &artifact.digest
        {
            return Err(Error::Invalid);
        }
        self.retain(repo, key, body.clone()).await;
        Ok(body)
    }

    pub(super) async fn cached(&self, repo: &Repository, key: &CacheKey) -> Option<Bytes> {
        let mut entries = self.entries.lock().await;
        let index = entries.iter().position(|entry| {
            entry.repo == repo.id
                && entry.epoch == repo.ownership_epoch
                && entry.placement == repo.identity
                && entry.key == *key
        })?;
        let entry = entries.remove(index)?;
        let body = entry.body.clone();
        entries.push_front(entry);
        Some(body)
    }

    pub(super) async fn retain(&self, repo: &Repository, key: CacheKey, body: Bytes) {
        let mut entries = self.entries.lock().await;
        entries.push_front(CacheEntry {
            repo: repo.id,
            epoch: repo.ownership_epoch,
            placement: repo.identity.clone(),
            key,
            body,
        });
        let mut total = 0u64;
        let keep = entries
            .iter()
            .take(1024)
            .take_while(|entry| {
                total += entry.body.len() as u64;
                total <= CACHE_BYTES
            })
            .count();
        entries.truncate(keep);
    }

    pub(in crate::api::datasets) async fn json<T: DeserializeOwned>(
        &self,
        repo: &Repository,
        artifact: &Artifact,
        maximum: u64,
    ) -> Result<T, Error> {
        Ok(serde_json::from_slice(
            &self.read(repo, artifact, maximum).await?,
        )?)
    }
}

fn object_path(repo: &Repository, artifact: &Artifact) -> object_store::path::Path {
    let digest = blake3::Hash::from_bytes(artifact.digest);
    repo.layout
        .repo_path(&format!("{PREFIX}/{}/objects/{digest}", repo.id))
}

fn verified_path(repo: &Repository, identity: blake3::Hash) -> object_store::path::Path {
    repo.layout
        .repo_path(&format!("{PREFIX}/{}/verified/{identity}.json", repo.id))
}

pub(in crate::api::datasets) async fn publish(
    cache: &Cache,
    repo: &Repository,
    body: Bytes,
    maximum: u64,
) -> Result<Artifact, Error> {
    let bytes = body.len() as u64;
    if bytes == 0 || bytes > maximum {
        return Err(Error::Input(
            "Dataset shard metadata exceeds its size limit",
        ));
    }
    let artifact = Artifact {
        digest: *blake3::hash(&body).as_bytes(),
        bytes,
    };
    let path = object_path(repo, &artifact);
    match cache.store(repo).create_strict(&path, body).await {
        Ok(()) => {}
        Err(StorageError::StateConflict { .. }) => {
            // Reuse a same-digest winner only after verifying its bytes.
            cache.read(repo, &artifact, maximum).await?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(artifact)
}

pub(in crate::api::datasets) async fn publish_json<T: Serialize + ?Sized>(
    cache: &Cache,
    repo: &Repository,
    item: &T,
    maximum: u64,
) -> Result<Artifact, Error> {
    publish(cache, repo, Bytes::from(serde_json::to_vec(item)?), maximum).await
}

pub(in crate::api::datasets) async fn lookup(
    cache: &Cache,
    repo: &Repository,
    identity: blake3::Hash,
) -> Result<Option<Artifact>, Error> {
    let path = verified_path(repo, identity);
    match cache.store(repo).get_immutable_bounded(&path, 256).await {
        Ok(body) => Ok(Some(serde_json::from_slice(&body)?)),
        Err(StorageError::NotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(in crate::api::datasets) async fn record(
    cache: &Cache,
    repo: &Repository,
    identity: blake3::Hash,
    artifact: &Artifact,
) -> Result<(), Error> {
    let path = verified_path(repo, identity);
    let bytes = Bytes::from(serde_json::to_vec(artifact)?);
    match cache.store(repo).create_strict(&path, bytes.clone()).await {
        Ok(()) => Ok(()),
        Err(StorageError::StateConflict { .. }) => {
            let winner = cache.store(repo).get_immutable_bounded(&path, 256).await?;
            if winner != bytes {
                return Err(Error::Invalid);
            }
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}
