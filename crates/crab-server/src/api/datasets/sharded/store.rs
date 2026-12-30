use std::collections::VecDeque;

use crab_storage::StorageError;
use serde::de::DeserializeOwned;
use tokio::sync::{Mutex, OnceCell};
use uuid::Uuid;

use super::*;

const PREFIX: &str = "v2/derived/dataset-shards-v1";
const CACHE_BYTES: u64 = 32 * 1024 * 1024;

pub(in crate::api::datasets) struct Cache {
    metrics: crate::metrics::Metrics,
    disk: Mutex<VecDeque<Arc<Posting>>>,
    entries: Mutex<VecDeque<CacheEntry>>,
}

struct Posting {
    repo: Uuid,
    epoch: u32,
    placement: crab_remote_git::RepositoryIdentity,
    organization: Option<Uuid>,
    personal: Option<String>,
    bytes: u64,
    digest: [u8; 32],
    dir: crate::local_disk::StagingDirectory,
}

struct CacheEntry {
    repo: Uuid,
    epoch: u32,
    placement: crab_remote_git::RepositoryIdentity,
    key: CacheKey,
    body: Arc<OnceCell<Bytes>>,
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
            disk: Default::default(),
            entries: Default::default(),
        }
    }

    fn store(&self, repo: &Repository) -> crab_storage::Store {
        self.metrics.datasets().index.observe(&repo.store)
    }

    #[cfg(test)]
    pub(in crate::api::datasets) async fn evict_for_qualification(&self) {
        self.disk.lock().await.clear();
        self.evict_memory().await;
    }

    #[cfg(test)]
    pub(in crate::api::datasets) async fn evict_memory(&self) {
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
        self.load(repo, key, self.read_origin(repo, artifact, maximum))
            .await
    }

    // Activation must test shared storage even when the initiating host has
    // all the files in memory. A warm hit cannot prove a cold replica can load.
    pub(in crate::api::datasets) async fn read_origin(
        &self,
        repo: &Repository,
        artifact: &Artifact,
        maximum: u64,
    ) -> Result<Bytes, Error> {
        if artifact.bytes == 0 || artifact.bytes > maximum {
            return Err(Error::Invalid);
        }
        let path = object_path(repo, artifact);
        let (body, _) = self
            .store(repo)
            .get_with_etag_bounded(&path, artifact.bytes)
            .await?;
        if body.len() as u64 != artifact.bytes || blake3::hash(&body).as_bytes() != &artifact.digest
        {
            return Err(Error::Invalid);
        }
        Ok(body)
    }

    // The published root authenticates the subrange digest independently
    // of the packed object. Cache only verified bytes, scoped like full reads.
    pub(in crate::api::datasets) async fn read_part(
        &self,
        repo: &Repository,
        server: &Server,
        file: &Artifact,
        offset: u64,
        part: &Artifact,
    ) -> Result<Bytes, Error> {
        let end = offset.checked_add(part.bytes).ok_or(Error::Invalid)?;
        if part.bytes == 0 || end > file.bytes {
            return Err(Error::Invalid);
        }
        let key = CacheKey::Derived(part.digest, part.bytes);
        self.load(repo, key, async {
            if let Some(body) = self.posting(repo, part).await {
                return Ok(body);
            }
            let path = object_path(repo, file);
            let body = self.store(repo).range_get(&path, offset..end).await?;
            if body.len() as u64 != part.bytes || blake3::hash(&body).as_bytes() != &part.digest {
                return Err(Error::Invalid);
            }
            self.remember(server, repo, part, &body).await;
            Ok(body)
        })
        .await
    }

    async fn posting(&self, repo: &Repository, part: &Artifact) -> Option<Bytes> {
        use tokio::io::AsyncReadExt;
        let entry = {
            let mut disk = self.disk.lock().await;
            let i = disk.iter().position(|entry| {
                entry.repo == repo.id
                    && entry.epoch == repo.ownership_epoch
                    && entry.placement == repo.identity
                    && entry.digest == part.digest
                    && entry.bytes == part.bytes
            })?;
            let entry = disk.remove(i)?;
            disk.push_front(entry.clone());
            entry
        };
        let mut data = Vec::with_capacity(part.bytes as usize);
        let file = tokio::fs::File::open(entry.dir.path().join("block"))
            .await
            .ok()?;
        file.take(part.bytes + 1)
            .read_to_end(&mut data)
            .await
            .ok()?;
        if data.len() as u64 == part.bytes && blake3::hash(&data).as_bytes() == &part.digest {
            return Some(data.into());
        }
        self.disk
            .lock()
            .await
            .retain(|item| !Arc::ptr_eq(item, &entry));
        None
    }

    async fn remember(&self, server: &Server, repo: &Repository, part: &Artifact, body: &Bytes) {
        let staging = &server.local_staging;
        // Never queue an optional fill behind Git or sandbox staging.
        if staging.available_bytes() < (256 << 20) + part.bytes {
            return;
        }
        let Ok(dir) = staging.create(part.bytes, &server.cancellation).await else {
            return;
        };
        if tokio::fs::write(dir.path().join("block"), body)
            .await
            .is_err()
        {
            return;
        }
        let entry = Arc::new(Posting {
            repo: repo.id,
            epoch: repo.ownership_epoch,
            placement: repo.identity.clone(),
            organization: repo.organization,
            personal: repo.personal_namespace.clone(),
            bytes: part.bytes,
            digest: part.digest,
            dir,
        });
        let mut disk = self.disk.lock().await;
        disk.push_front(entry);
        let (mut tenant, mut total) = (0, 0);
        disk.retain(|item| {
            if item.organization == repo.organization && item.personal == repo.personal_namespace {
                tenant += item.bytes;
                if tenant > CACHE_BYTES {
                    return false;
                }
            }
            total += item.bytes;
            total <= 4 * CACHE_BYTES
        });
        disk.truncate(1024);
    }

    pub(super) async fn load<E: From<Error>>(
        &self,
        repo: &Repository,
        key: CacheKey,
        fetch: impl Future<Output = Result<Bytes, E>>,
    ) -> Result<Bytes, E> {
        let mut entries = self.entries.lock().await;
        let body = if let Some(index) = entries.iter().position(|entry| {
            entry.repo == repo.id
                && entry.epoch == repo.ownership_epoch
                && entry.placement == repo.identity
                && entry.key == key
        }) {
            let entry = entries.remove(index).ok_or(Error::Invalid)?;
            let body = Arc::clone(&entry.body);
            entries.push_front(entry);
            body
        } else {
            let body = Arc::new(OnceCell::new());
            entries.push_front(CacheEntry {
                repo: repo.id,
                epoch: repo.ownership_epoch,
                placement: repo.identity.clone(),
                key,
                body: Arc::clone(&body),
            });
            // Charge the declared bytes before any I/O so concurrent misses
            // cannot all fill the cache against the same available capacity.
            let mut remaining = CACHE_BYTES;
            let keep = entries
                .iter()
                .take(1024)
                .take_while(|entry| {
                    let bytes = match &entry.key {
                        CacheKey::Derived(_, bytes) => *bytes,
                        CacheKey::Lfs(_, _, range) => range.end - range.start,
                    };
                    if bytes > remaining {
                        return false;
                    }
                    remaining -= bytes;
                    true
                })
                .count();
            entries.truncate(keep);
            body
        };
        drop(entries);
        // Only successful verified bodies are shared. If the reader fails or
        // disconnects, a waiter can retry under its own authorization and deadline.
        body.get_or_try_init(|| fetch).await.cloned()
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

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
