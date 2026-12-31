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
    time::Duration,
};
use uuid::Uuid;

pub(crate) struct RepositorySet {
    pub(super) current: RwLock<RepositoryIndex>,
    /// Each install builds on the previous one, so a repository keeps one push log.
    install: tokio::sync::Mutex<()>,
}

/// Cleanup alone may follow a tombstone to storage outside request routing.
#[derive(Clone, Copy)]
pub(crate) struct CleanupRepositories<'a> {
    pub(crate) live: &'a RepositorySet,
    pub(crate) catalog: Option<&'a CatalogStore>,
}

impl CleanupRepositories<'_> {
    pub(crate) async fn find(self, id: Uuid) -> Result<Option<Arc<Repository>>> {
        if let Some(repo) = self.live.by_id(id) {
            return Ok(Some(repo));
        }
        Ok(self.deleted(id).await?.map(Arc::new))
    }

    pub(crate) async fn deleted(self, id: Uuid) -> Result<Option<Repository>> {
        let Some(catalog) = self.catalog else {
            return Ok(None);
        };
        let (document, _) = catalog.load_snapshot().await?;
        document
            .deleted_repository(id)
            .map(|deleted| describe_record(catalog, &deleted.repository))
            .transpose()
    }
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

    /// Finds a repository by a name that a person wrote, in any case.
    pub(crate) fn named(&self, owner: &str, name: &str) -> Option<Arc<Repository>> {
        let current = self
            .current
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut repositories = current.by_name.values();
        repositories
            .find(|repo| {
                repo.config.owner.eq_ignore_ascii_case(owner)
                    && repo.config.name.eq_ignore_ascii_case(name)
            })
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
        let _install = self.install.lock().await;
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
        // The next refresh asks again for a Cell whose owner cannot be reached.
        cells
            .verify_repositories(unverified, Duration::ZERO)
            .await?;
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
            install: Default::default(),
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
            let previous = previous.get(&record.id).map(|entry| &*entry.repository);
            let repository = materialize_record(catalog, &record)
                .await?
                .continuing(previous);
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
    let mut repository = describe_record(catalog, record)?;
    let root = crab_metadata::capsule_protocol::load_root(&repository.layout)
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
    repository.config.default_branch = default_branch.to_owned();
    Ok(repository)
}

// Only Git knows the default branch. Storage cleanup does not need it.
pub(crate) fn describe_record(
    catalog: &CatalogStore,
    record: &CatalogRecord,
) -> Result<Repository> {
    let prefix = catalog.root().repository_prefix(&record.prefix)?;
    let layout = catalog.root().repository_layout(prefix.clone());
    let mut repository = Repository::new(
        record.id,
        record.runtime_config(catalog.root(), "main")?,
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
#[path = "catalog_tests.rs"]
mod tests;
