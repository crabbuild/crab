//! Materialize and atomically install repository catalog snapshots.

use super::Repository;
use crate::{
    Result,
    catalog::{CatalogDocument, CatalogRecord, CatalogStore, RepositoryApplicationState},
    cells::CellClient,
};
use crab_remote_git::RepositoryIdentity;
use std::{
    collections::{BTreeMap, HashMap},
    ops::Bound::{Excluded, Unbounded},
    sync::{Arc, RwLock},
};
use uuid::Uuid;

pub(crate) struct RepositorySet {
    pub(super) current: RwLock<RepositoryIndex>,
}

pub(crate) struct RepositoryIndex {
    version: u64,
    pub(super) by_name: BTreeMap<(String, String), Arc<Repository>>,
    by_id: HashMap<Uuid, (String, String)>,
    catalog: Arc<HashMap<Uuid, Arc<CatalogEntry>>>,
}

struct CatalogEntry {
    record: CatalogRecord,
    repository: Arc<Repository>,
}

impl RepositorySet {
    pub(crate) fn version(&self) -> u64 {
        self.current
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .version
    }

    pub(crate) fn get(&self, key: &(String, String)) -> Option<Arc<Repository>> {
        self.current
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_name
            .get(key)
            .cloned()
    }

    pub(crate) fn by_id(&self, id: Uuid) -> Option<Arc<Repository>> {
        let current = self
            .current
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        current
            .by_id
            .get(&id)
            .and_then(|key| current.by_name.get(key))
            .cloned()
    }

    pub(crate) fn values(&self) -> Vec<Arc<Repository>> {
        self.current
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_name
            .values()
            .cloned()
            .collect()
    }

    /// Advance a background scan by name without retaining the catalog lock across I/O.
    pub(crate) fn next_batch(
        &self,
        after: &mut Option<(String, String)>,
        limit: usize,
    ) -> Vec<Arc<Repository>> {
        let current = self
            .current
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut remaining = current
            .by_name
            .range((after.as_ref().map_or(Unbounded, Excluded), Unbounded));
        let mut last = None;
        let page = remaining
            .by_ref()
            .take(limit)
            .map(|(key, repo)| {
                last = Some(key);
                Arc::clone(repo)
            })
            .collect();
        // Resume by key even if a refresh removes or renames the last repository.
        *after = if remaining.next().is_some() {
            last.cloned()
        } else {
            None
        };
        page
    }

    pub(crate) fn len(&self) -> usize {
        self.current
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_name
            .len()
    }

    pub(crate) fn replace(&self, next: RepositoryIndex) {
        let mut current = self
            .current
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Import and refresh await metadata independently. Publish revision and
        // both indexes together so a late snapshot cannot restore revoked access.
        if next.version <= current.version {
            return;
        }
        let version = next.version;
        *current = next;
        drop(current);
        tracing::info!(catalog_version = version, "repository catalog refreshed");
    }

    pub(crate) async fn install_catalog(
        &self,
        catalog: &CatalogStore,
        document: CatalogDocument,
        cells: &CellClient,
    ) -> Result<()> {
        let previous = {
            let current = self
                .current
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if document.version <= current.version {
                return Ok(());
            }
            Arc::clone(&current.catalog)
        };
        let unverified = document
            .repositories
            .iter()
            .filter(|record| {
                record.application == RepositoryApplicationState::CellReady
                    && previous.get(&record.id).is_none_or(|entry| {
                        entry.record.prefix != record.prefix
                            || entry.record.placement_generation != record.placement_generation
                    })
            })
            .map(|record| record.id)
            .collect::<Vec<_>>();
        // A previously installed placement has already crossed the readiness
        // gate. New placements are all verified before replacing either index.
        cells.verify_repositories(unverified).await?;
        self.replace(materialize_with_previous(catalog, document, &previous).await?);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn get_mut(&mut self, key: &(String, String)) -> Option<&mut Repository> {
        self.current
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_name
            .get_mut(key)
            .and_then(Arc::get_mut)
    }
}

#[cfg(test)]
impl From<BTreeMap<(String, String), Repository>> for RepositorySet {
    fn from(repositories: BTreeMap<(String, String), Repository>) -> Self {
        RepositoryIndex::new(
            0,
            repositories
                .into_iter()
                .map(|(key, repository)| (key, Arc::new(repository)))
                .collect(),
        )
        .into()
    }
}

#[cfg(test)]
impl From<BTreeMap<(String, String), Arc<Repository>>> for RepositorySet {
    fn from(repositories: BTreeMap<(String, String), Arc<Repository>>) -> Self {
        RepositoryIndex::new(0, repositories).into()
    }
}

impl From<RepositoryIndex> for RepositorySet {
    fn from(repositories: RepositoryIndex) -> Self {
        Self {
            current: RwLock::new(repositories),
        }
    }
}

impl RepositoryIndex {
    pub(crate) fn new(version: u64, by_name: BTreeMap<(String, String), Arc<Repository>>) -> Self {
        let by_id = by_name
            .iter()
            .map(|(key, repository)| (repository.id, key.clone()))
            .collect();
        Self {
            version,
            by_name,
            by_id,
            catalog: Arc::new(HashMap::new()),
        }
    }
}

pub(crate) async fn materialize(
    catalog: &CatalogStore,
    document: CatalogDocument,
) -> Result<RepositoryIndex> {
    materialize_with_previous(catalog, document, &HashMap::new()).await
}

async fn materialize_with_previous(
    catalog: &CatalogStore,
    document: CatalogDocument,
    previous: &HashMap<Uuid, Arc<CatalogEntry>>,
) -> Result<RepositoryIndex> {
    let version = document.version;
    let mut repositories = BTreeMap::new();
    let mut entries = HashMap::new();
    for record in document
        .repositories
        .into_iter()
        .filter(|record| record.application == RepositoryApplicationState::CellReady)
    {
        let entry = if let Some(entry) = previous
            .get(&record.id)
            .filter(|entry| entry.record == record)
        {
            Arc::clone(entry)
        } else {
            let repository = materialize_record(catalog, &record).await?;
            // Pending imports use the native materializer before the catalog
            // publishes readiness. Attach viewer bindings only in the live index.
            let root = catalog.root();
            let read_layout =
                crate::server::storage::repository_read_layout(root, &repository.layout)
                    .await?
                    .map(|layout| {
                        RepositoryIdentity::new(
                            format!("cdn:{}", root.provider_namespace),
                            layout.repo_prefix().to_owned(),
                            record.placement_generation,
                        )
                        .map(|identity| (layout, identity))
                    })
                    .transpose()?;
            Arc::new(CatalogEntry {
                record,
                repository: Arc::new(repository.with_read_layout(read_layout)),
            })
        };
        repositories.insert(
            (entry.record.owner.clone(), entry.record.name.clone()),
            Arc::clone(&entry.repository),
        );
        entries.insert(entry.record.id, entry);
    }
    let mut index = RepositoryIndex::new(version, repositories);
    index.catalog = Arc::new(entries);
    Ok(index)
}

pub(crate) async fn materialize_record(
    catalog: &CatalogStore,
    record: &crate::catalog::CatalogRecord,
) -> Result<Repository> {
    let prefix = catalog.root().repository_prefix(&record.prefix)?;
    let layout = catalog.root().repository_layout(prefix.clone());
    let root = crab_metadata::capsule_protocol::load_root(&layout)
        .await
        .map_err(|source| crate::Error::Settings {
            source: Box::new(source),
        })?;
    let default_branch = root
        .record()
        .root()
        .head()
        .strip_prefix("refs/heads/")
        .ok_or(crate::Error::Config(
            "catalog repository HEAD must name a branch",
        ))?;
    let entry = record.runtime_config(catalog.root(), default_branch)?;
    let mut repository = Repository::new(
        record.id,
        entry.clone(),
        layout,
        RepositoryIdentity::new(
            catalog.root().provider_namespace.clone(),
            prefix,
            record.placement_generation,
        )?,
    );
    repository.organization = record.organization_id();
    repository.personal_namespace = record.personal_namespace();
    repository.created_at_ms = record.created_at_ms;
    repository.ownership_epoch = record.ownership_epoch;
    repository.property_seed = record.property_seed;
    repository.forked_from = record.forked_from;
    repository.public_fork = record.is_public_fork();
    repository.mirror = record.mirror.as_ref().map(|mirror| mirror.source.clone());
    repository.topics.clone_from(&record.topics.names);
    repository.homepage.clone_from(&record.attributes.homepage);
    repository.license.clone_from(&record.attributes.license);
    repository.is_template = record.attributes.is_template;
    Ok(repository)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crab_storage::Store;

    #[tokio::test]
    async fn background_scan_continues_after_catalog_replacement_and_wraps() {
        let catalog = CatalogStore::new(crate::storage_root::StorageRoot::memory(
            Store::new(Arc::new(object_store::memory::InMemory::new())),
            "catalog-scan",
        ));
        for name in ["a", "b", "c"] {
            let record = catalog
                .create_repository(
                    "team".into(),
                    name.into(),
                    format!("team/{name}"),
                    "main".into(),
                    String::new(),
                    Vec::new(),
                )
                .await
                .unwrap();
            catalog.mark_cell_ready(record.id).await.unwrap();
        }
        let (mut document, _) = catalog.load().await.unwrap();
        let repositories =
            RepositorySet::from(materialize(&catalog, document.clone()).await.unwrap());
        let mut cursor = None;
        let page = repositories.next_batch(&mut cursor, 2);
        assert_eq!(
            page.iter()
                .map(|repo| repo.config.name.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        document.repositories.retain(|record| record.name != "b");
        document.version += 1;
        repositories.replace(materialize(&catalog, document).await.unwrap());
        let page = repositories.next_batch(&mut cursor, 2);
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].config.name, "c");
        assert!(cursor.is_none());
        let page = repositories.next_batch(&mut cursor, 2);
        assert_eq!(
            page.iter()
                .map(|repo| repo.config.name.as_str())
                .collect::<Vec<_>>(),
            ["a", "c"]
        );
        assert!(cursor.is_none());
    }

    #[tokio::test]
    async fn catalog_refresh_reuses_unchanged_repositories() {
        let storage = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let catalog = CatalogStore::new(crate::storage_root::StorageRoot::memory(
            storage,
            "catalog-refresh",
        ));
        let mut records = Vec::new();
        for name in ["unchanged", "edited"] {
            let record = catalog
                .create_repository(
                    "team".into(),
                    name.into(),
                    format!("team/{name}"),
                    "main".into(),
                    String::new(),
                    Vec::new(),
                )
                .await
                .unwrap();
            catalog.mark_cell_ready(record.id).await.unwrap();
            records.push(record);
        }
        let (initial, _) = catalog.load().await.unwrap();
        let previous = materialize(&catalog, initial).await.unwrap();
        let unchanged = &previous.catalog[&records[0].id].repository;
        // The refreshed edit must still install if an unrelated Git placement
        // is temporarily unavailable. The reused runtime can report that error.
        unchanged
            .store
            .delete(&unchanged.layout.capsule_root_path())
            .await
            .unwrap();
        catalog
            .set_members(
                "team",
                "edited",
                vec![crate::RepositoryMember {
                    subject: "maintainer".into(),
                    name: "Maintainer".into(),
                    access: crate::RepositoryAccess::Write,
                }],
                false,
            )
            .await
            .unwrap();
        let (document, _) = catalog.load().await.unwrap();
        let refreshed = materialize_with_previous(&catalog, document, &previous.catalog)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(
            unchanged,
            &refreshed.catalog[&records[0].id].repository
        ));
        assert_eq!(
            refreshed.catalog[&records[1].id].repository.config.members[0].subject,
            "maintainer"
        );
    }

    #[tokio::test]
    async fn delayed_catalog_materialization_preserves_newer_membership() {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let catalog = CatalogStore::new(crate::storage_root::StorageRoot::memory(
            store,
            "catalog-ordering",
        ));
        let member = crate::RepositoryMember {
            subject: "revoked-member".into(),
            name: "Member".into(),
            access: crate::RepositoryAccess::Write,
        };
        let record = catalog
            .create_repository(
                "team".into(),
                "project".into(),
                "team/project".into(),
                "main".into(),
                String::new(),
                vec![member],
            )
            .await
            .unwrap();
        catalog.mark_cell_ready(record.id).await.unwrap();
        // Import and periodic refresh both load a document before awaiting Git
        // metadata. An older import may finish after refresh installs revocation.
        let (delayed, _) = catalog.load().await.unwrap();
        catalog
            .set_members("team", "project", Vec::new(), false)
            .await
            .unwrap();
        let (current, _) = catalog.load().await.unwrap();
        let repositories = RepositorySet::from(materialize(&catalog, current).await.unwrap());
        repositories.replace(materialize(&catalog, delayed).await.unwrap());
        assert!(
            repositories
                .by_id(record.id)
                .unwrap()
                .config
                .members
                .is_empty()
        );
    }
}
