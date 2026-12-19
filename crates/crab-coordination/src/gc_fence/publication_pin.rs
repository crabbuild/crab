use futures_util::{StreamExt, TryStreamExt, stream::BoxStream};
use object_store::ObjectStoreExt;
use uuid::Uuid;

use super::*;

/// Durable GC protection for a publisher's unacknowledged decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicationPin {
    pub repository: Uuid,
    pub epoch: u64,
    pub attempt: Uuid,
}

fn prefix(domain: &str) -> Result<String> {
    Ok(format!(
        "{}/internal/publication-pins",
        push_locks_prefix(domain)?
    ))
}

impl PublicationPin {
    fn path(self, domain: &str) -> Result<Path> {
        Ok(Path::from(format!(
            "{}/{}/{}/{}",
            prefix(domain)?,
            self.repository,
            self.epoch,
            self.attempt
        )))
    }

    /// Stream the bounded key identities a recovery worker must consider.
    pub fn repositories<'a>(
        store: &'a Arc<dyn ObjectStore>,
        domain: &str,
    ) -> Result<BoxStream<'a, Result<Uuid>>> {
        let key = prefix(domain)?;
        let path = Path::from(key.clone());
        Ok(store
            .list(Some(&path))
            .map(move |entry| {
                let entry = entry.map_err(|source| store_error(&key, source))?;
                let repository = entry
                    .location
                    .as_ref()
                    .strip_prefix(&key)
                    .and_then(|value| value.strip_prefix('/'))
                    .and_then(|value| value.split('/').next())
                    .and_then(|value| Uuid::parse_str(value).ok())
                    .ok_or_else(|| malformed(&key, "invalid publication pin repository"))?;
                Ok(repository)
            })
            .boxed())
    }

    /// List a bounded batch of pins from displaced epochs for one repository.
    pub async fn displaced(
        store: &Arc<dyn ObjectStore>,
        domain: &str,
        repository: Uuid,
        epoch: u64,
    ) -> Result<Vec<Self>> {
        let key = format!("{}/{repository}", prefix(domain)?);
        let path = Path::from(key.clone());
        let mut entries = store.list(Some(&path));
        let mut result = Vec::new();
        for _ in 0..64 {
            let Some(entry) = entries
                .try_next()
                .await
                .map_err(|source| store_error(&key, source))?
            else {
                break;
            };
            let Some(relative) = entry
                .location
                .as_ref()
                .strip_prefix(&key)
                .and_then(|value| value.strip_prefix('/'))
            else {
                return Err(malformed(&key, "publication pin escaped its repository"));
            };
            let (owner, attempt) = relative
                .split_once('/')
                .ok_or_else(|| malformed(&key, "invalid publication pin key"))?;
            let owner: u64 = owner
                .parse()
                .map_err(|_| malformed(&key, "invalid publication pin epoch"))?;
            let attempt = Uuid::parse_str(attempt)
                .map_err(|_| malformed(&key, "invalid publication pin identity"))?;
            if owner < epoch {
                result.push(Self {
                    repository,
                    epoch: owner,
                    attempt,
                });
            }
        }
        Ok(result)
    }

    /// Release only a completed or durably fenced publication's exact pin.
    pub async fn retire(self, store: &Arc<dyn ObjectStore>, domain: &str) -> Result<()> {
        let path = self.path(domain)?;
        match store.delete(&path).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(source) => Err(store_error(path.as_ref(), source)),
        }
    }
}

impl GcFenceLease {
    /// Keep unpublished dependencies reachable for recovery after writer expiry.
    pub async fn pin_publication(&self, pin: PublicationPin) -> Result<()> {
        self.create_pin(pin).await?;
        self.renew().await
    }

    /// Pin global then repository content under two heartbeat-maintained writer leases.
    ///
    /// The caller must retire both pins on failure before abandoning the attempt.
    /// This checks live ownership after both PUTs without extending either lease.
    pub async fn pin_publication_pair(&self, repo: &Self, pin: PublicationPin) -> Result<()> {
        if !Arc::ptr_eq(&self.inner.store, &repo.inner.store) || self.holder() == repo.holder() {
            return Err(malformed(&self.inner.path, "expected paired GC writers"));
        }
        // Recovery discovers repository pins through the global copy. Heartbeats
        // must remain free to run during both potentially slow writes.
        self.create_pin(pin).await?;
        repo.create_pin(pin).await?;

        // Serialize with release and heartbeats in a stable order even if two
        // callers borrow the same pair in reverse order.
        let mut writers = [&self.inner, &repo.inner];
        writers.sort_unstable_by(|a, b| a.holder.cmp(&b.holder));
        let _first = writers[0].operation.lock().await;
        let _second = writers[1].operation.lock().await;
        let (global_expiry, repo_expiry) =
            tokio::try_join!(self.writer_expiry(), repo.writer_expiry())?;
        // A sweep may have entered during a PUT. One provider clock sample
        // after both ledger reads must prove even the earlier expiry is live.
        if global_expiry <= repo_expiry {
            self.inner.validate_expiry(global_expiry).await
        } else {
            repo.inner.validate_expiry(repo_expiry).await
        }
    }

    async fn writer_expiry(&self) -> Result<i64> {
        let inner = &self.inner;
        let Claim::Writer {
            path,
            offset,
            admitted,
            ..
        } = &inner.claim
        else {
            return Err(inner.lost());
        };
        let (control, _) = inner.control().await?;
        if inner.released.load(Ordering::Acquire)
            || control.schema_version != admitted.schema_version
        {
            return Err(inner.lost());
        }
        let (ledger, _) = load_ledger(&inner.store, path, &control).await?;
        let slot = &ledger.slots[*offset];
        slot.writer
            .as_ref()
            .filter(|writer| slot.epoch == admitted.epoch && writer.holder == inner.holder)
            .map(|writer| writer.expires_at_backend)
            .ok_or_else(|| inner.lost())
    }

    async fn create_pin(&self, pin: PublicationPin) -> Result<()> {
        if !matches!(self.inner.claim, Claim::Writer { .. }) {
            return Err(malformed(
                &self.inner.path,
                "publication pins require a writer lease",
            ));
        }
        let path = pin.path(&self.inner.domain)?;
        match create_strict(&self.inner.store, &path, Bytes::new()).await {
            Ok(_) => {}
            Err(source) if conditional_conflict(&source) => {}
            Err(source) => return Err(store_error(path.as_ref(), source)),
        }
        Ok(())
    }
}

pub(super) async fn ensure_empty(store: &Arc<dyn ObjectStore>, domain: &str) -> Result<()> {
    let path = Path::from(prefix(domain)?);
    if let Some(object) = store
        .list(Some(&path))
        .try_next()
        .await
        .map_err(|source| store_error(path.as_ref(), source))?
    {
        return Err(CoordinationError::Configuration {
            key: object.location.to_string(),
            origin: "GC is blocked by an unresolved publication".into(),
        });
    }
    Ok(())
}
