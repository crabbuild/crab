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
        // A sweep may already have entered if the writer expired during the
        // PUT. Only a confirmed live writer can proceed from pin to decision.
        self.renew().await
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
