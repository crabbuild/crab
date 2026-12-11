use std::sync::Arc;

use crab_storage::ETag;

use super::{
    CatalogBackend, CatalogDocument, CatalogError, CatalogRecord, CatalogStore, MembershipSnapshot,
    RepositoryApplicationState,
};

#[cfg(test)]
#[derive(serde::Deserialize)]
struct CatalogSchema {
    schema_version: u32,
}

impl CatalogStore {
    pub(crate) async fn named_binding(
        &self,
        owner: &str,
        name: &str,
    ) -> Result<Option<(uuid::Uuid, bool)>, CatalogError> {
        let key = super::rename::name_key(owner, name);
        match &self.backend {
            CatalogBackend::Cellar(client) => self.cellar_name(client, &key).await,
            #[cfg(test)]
            CatalogBackend::Fixture => {
                let (document, _) = self.load_snapshot().await?;
                Ok(document.repositories.iter().find_map(|record| {
                    record.names().find_map(|(binding, canonical)| {
                        (binding == key).then_some((record.id, canonical))
                    })
                }))
            }
        }
    }

    pub async fn load(&self) -> Result<(CatalogDocument, Option<ETag>), CatalogError> {
        let (document, etag) = self.load_snapshot().await?;
        Ok((document.as_ref().clone(), etag))
    }

    pub(crate) async fn load_snapshot(
        &self,
    ) -> Result<(Arc<CatalogDocument>, Option<ETag>), CatalogError> {
        match &self.backend {
            CatalogBackend::Cellar(client) => self.load_cellar(client).await,
            #[cfg(test)]
            CatalogBackend::Fixture => self.load_fixture().await,
        }
    }

    #[cfg(test)]
    async fn load_fixture(&self) -> Result<(Arc<CatalogDocument>, Option<ETag>), CatalogError> {
        use super::{CachedCatalog, MAX_CATALOG_BYTES, SCHEMA_VERSION, stable_identity};
        use crab_storage::StorageError;
        let previous = self.latest.read().await.clone();
        if let Some(previous) = previous {
            // Every reuse needs a fresh provider token, or a warm reader could
            // retain revoked access. Cache locks never cover provider I/O.
            let current = match self.root.store.head(&self.path).await {
                Ok(current) => current,
                Err(StorageError::NotFound { .. }) => {
                    *self.latest.write().await = None;
                    return Ok((Arc::new(CatalogDocument::default()), None));
                }
                Err(error) => return Err(error.into()),
            };
            if current.e_tag == previous.etag.e_tag
                && current.version == previous.etag.version
                && current.size == previous.size
            {
                return Ok((previous.document, Some(previous.etag)));
            }
        }
        let (body, etag) = match self
            .root
            .store
            .get_with_etag_bounded(&self.path, MAX_CATALOG_BYTES)
            .await
        {
            Ok(value) => value,
            Err(StorageError::NotFound { .. }) => {
                *self.latest.write().await = None;
                return Ok((Arc::new(CatalogDocument::default()), None));
            }
            Err(error) => return Err(error.into()),
        };
        let schema: CatalogSchema = serde_json::from_slice(&body)?;
        if schema.schema_version != SCHEMA_VERSION {
            return Err(CatalogError::Invalid("unsupported catalog schema"));
        }
        let document: CatalogDocument = serde_json::from_slice(&body)?;
        document.validate(&self.root)?;
        let document = Arc::new(document);
        let validated = stable_identity(&etag).then(|| CachedCatalog {
            document: document.clone(),
            etag: etag.clone(),
            size: body.len() as u64,
        });
        *self.latest.write().await = validated;
        Ok((document, Some(etag)))
    }

    pub async fn membership(
        &self,
        owner: &str,
        name: &str,
    ) -> Result<MembershipSnapshot, CatalogError> {
        let repository = match &self.backend {
            CatalogBackend::Cellar(client) => {
                let key = super::rename::name_key(owner, name);
                let Some((id, true)) = self.cellar_name(client, &key).await? else {
                    return Err(CatalogError::NotFound);
                };
                Some(id)
            }
            #[cfg(test)]
            CatalogBackend::Fixture => None,
        };
        let (document, _) = self.load_snapshot().await?;
        let record = document
            .repositories
            .iter()
            .find(|record| {
                repository.is_none_or(|id| record.id == id)
                    && record.owner.eq_ignore_ascii_case(owner)
                    && record.name.eq_ignore_ascii_case(name)
            })
            .ok_or(CatalogError::NotFound)?;
        document.membership_snapshot(record)
    }

    pub(crate) async fn membership_for_repository(
        &self,
        id: uuid::Uuid,
        owner: &str,
        name: &str,
    ) -> Result<MembershipSnapshot, CatalogError> {
        let ((), snapshot) = self.repository_access(id, owner, name, |_| Ok(())).await?;
        Ok(snapshot)
    }

    pub(crate) async fn ready_repository_access(
        &self,
        owner: &str,
        name: &str,
    ) -> Result<(crate::RepositoryConfig, MembershipSnapshot), CatalogError> {
        let Some((id, true)) = self.named_binding(owner, name).await? else {
            return Err(CatalogError::NotFound);
        };
        // Check readiness and the exact name on the same repository row that
        // supplies the grants. A name binding alone can outlive that row.
        self.repository_access(id, owner, name, |record| {
            if record.application != RepositoryApplicationState::CellReady {
                return Err(CatalogError::NotFound);
            }
            record.runtime_config(self.root(), crate::config::DEFAULT_REPOSITORY_BRANCH)
        })
        .await
    }

    async fn repository_access<T>(
        &self,
        id: uuid::Uuid,
        owner: &str,
        name: &str,
        select: impl Fn(&CatalogRecord) -> Result<T, CatalogError>,
    ) -> Result<(T, MembershipSnapshot), CatalogError> {
        match &self.backend {
            CatalogBackend::Cellar(client) => {
                self.cellar_repository_access(client, id, owner, name, select)
                    .await
            }
            #[cfg(test)]
            CatalogBackend::Fixture => {
                let (document, _) = self.load_snapshot().await?;
                let record = super::cellar::bound_record(&document.repositories, id, owner, name)?;
                Ok((select(record)?, document.membership_snapshot(record)?))
            }
        }
    }
}
