use std::sync::{Arc, OnceLock};

use crab_metadata::git_object_locator::{GitLocatorCoverage, GitObjectCatalogIdentity};
use crab_metadata::manifests::{Manifest, PackManifestEntry};
use crab_metadata::shallow_closure::ShallowClosureDescriptor;
use crab_storage::{Store, StoreLayout};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use crate::commit_graph::CommitGraphIndex;
use crate::inventory::PackInventory;
use crate::pack_space::{PackSpace, ResponseSpace};
use crate::path_state::PathStateIndex;
use crate::reader::RemoteGitReader;
use crate::{
    CorruptionStage, Error, OperationContext, RemoteGitRuntime, RepositoryIdentity,
    RepositoryOptions, RepositoryRefs, Result,
};

/// The manifest hashes that indexes derived from a state name as their source.
#[derive(Clone)]
pub(crate) struct ManifestBinding {
    pub(crate) pack_index_hash: Arc<str>,
    pub(crate) git_validation_digest: Arc<str>,
}

impl From<&Manifest> for ManifestBinding {
    fn from(manifest: &Manifest) -> Self {
        Self {
            pack_index_hash: Arc::from(manifest.pack_index_hash.as_str()),
            git_validation_digest: Arc::from(manifest.git_validation_digest.as_str()),
        }
    }
}

/// Immutable repository facts shared by handles and snapshots.
#[derive(Clone)]
pub(crate) struct RepositoryState {
    pub(crate) pointer_intent_unavailable: bool,
    pub(crate) pointer_catalog: Option<Arc<crab_metadata::capsule_protocol::PointerCatalogLookup>>,
    pub(crate) store: Store,
    pub(crate) layout: StoreLayout<Store>,
    pub(crate) runtime: Arc<RemoteGitRuntime>,
    /// Replaces the disk space that the runtime shares between responses.
    pub(crate) pack_space: Option<Arc<dyn PackSpace>>,
    pub(crate) identity: RepositoryIdentity,
    pub(crate) options: RepositoryOptions,
    pub(crate) generation: u64,
    /// Read through [`Self::manifest`], which fills it when an index asks.
    pub(crate) manifest: OnceLock<ManifestBinding>,
    pub(crate) manifest_etag: String,
    /// Catalog for exact-generation APIs such as visibility and complete-pack transfer.
    pub(crate) catalog_identity: Option<GitObjectCatalogIdentity>,
    /// Catalog usable for object lookup, including beneath a bounded journal overlay.
    pub(crate) lookup_catalog_identity: Option<GitObjectCatalogIdentity>,
    pub(crate) inventory: Arc<PackInventory>,
    pub(crate) refs: RepositoryRefs,
    pub(crate) reader: Option<Arc<RemoteGitReader>>,
    pub(crate) commit_graph: Option<Arc<CommitGraphIndex>>,
    pub(crate) path_state_hash: Option<Arc<str>>,
    pub(crate) path_state: OnceCell<Arc<PathStateIndex>>,
    pub(crate) shallow_closure: Option<Arc<ShallowClosureDescriptor>>,
}

impl RepositoryState {
    fn pack_space(&self) -> Option<&Arc<dyn PackSpace>> {
        self.pack_space.as_ref().or(self.runtime.pack_space())
    }

    /// Most local disk space that one response can take.
    pub(crate) fn response_capacity(&self) -> u64 {
        self.pack_space().map_or(u64::MAX, |space| space.capacity())
    }

    /// Take local disk space for the files of one response.
    pub(crate) async fn response_space(
        &self,
        bytes: u64,
        cancellation: &CancellationToken,
    ) -> Result<ResponseSpace> {
        let space = ResponseSpace::new(self.pack_space().cloned());
        space.grow_to(bytes, cancellation).await?;
        Ok(space)
    }

    /// Name this state as its derived indexes do.
    ///
    /// Sealing hashes every ref and pack, which most operations never need.
    pub(crate) fn manifest(&self) -> Result<&ManifestBinding> {
        if let Some(manifest) = self.manifest.get() {
            return Ok(manifest);
        }
        let mut packs = self
            .inventory
            .packs()
            .map(|pack| PackManifestEntry::from(*pack))
            .collect::<Vec<_>>();
        packs.sort_unstable_by(|left, right| left.pack_id.cmp(&right.pack_id));
        let head = self.refs.head.as_ref().map(|head| &head.name);
        let head = head.or(self.refs.unborn_head.as_ref());
        let refs = self.refs.entries.iter();
        let targets = refs.clone().map(|r| (r.name.clone(), r.target.to_string()));
        let peeled = refs.filter_map(|r| Some((r.name.clone(), r.peeled?.to_string())));
        let manifest = Manifest::for_git_state(
            head.map_or("", String::as_str),
            self.generation,
            targets.collect(),
            peeled.collect(),
            &packs,
        )
        .map_err(Error::Metadata)?;
        Ok(self.manifest.get_or_init(|| (&manifest).into()))
    }

    pub(crate) fn coverage(&self) -> Option<GitLocatorCoverage> {
        self.catalog_identity.map(|catalog| GitLocatorCoverage {
            generation: catalog.generation,
            pack_index_hash: catalog.pack_index_hash,
        })
    }

    pub(crate) async fn path_state(
        &self,
        operation: &OperationContext,
    ) -> Result<Option<&Arc<PathStateIndex>>> {
        let Some(hash) = self.path_state_hash.as_deref() else {
            return Ok(None);
        };
        operation.ensure_active()?;
        let graph = self.commit_graph.as_ref().ok_or(Error::Corrupt {
            stage: CorruptionStage::PathState,
        })?;
        let store = self
            .store
            .clone()
            .with_read_admission(operation.read_admission());
        let runtime_cancellation = self.runtime.background_cancellation();
        let load = self.path_state.get_or_try_init(|| async {
            let index = PathStateIndex::load(
                &store,
                &self.layout,
                hash,
                graph,
                self.options.object_limits().max_path_state_bytes,
                operation.cancellation(),
                &runtime_cancellation,
            )
            .await?;
            self.load_local_files(&index);
            Ok::<_, Error>(Arc::new(index))
        });
        let index = tokio::select! {
            biased;
            () = operation.cancellation().cancelled() => return Err(Error::Cancelled),
            () = runtime_cancellation.cancelled() => return Err(Error::Cancelled),
            result = load => result?,
        };
        Ok(Some(index))
    }

    /// Copy what attribution reads in small pieces to the local disk, if a server has one
    /// for that. Nobody waits for it: a read goes to the origin as long as its copy is
    /// missing.
    fn load_local_files(&self, index: &PathStateIndex) {
        let mut files = index.files();
        files.extend(self.reader.iter().flat_map(|reader| reader.local_files()));
        let store = self.store.clone();
        let shutdown = self.runtime.background_cancellation();
        self.runtime.track_cleanup(async move {
            let load = store.load_local_blocks(&files);
            shutdown.run_until_cancelled(load).await;
        });
    }
}
