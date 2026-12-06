use std::{collections::VecDeque, ops::Range, path::Path, sync::Arc};

use crab_cache_store::{CacheConfig, CachingStore, VerifiedXorbCache, XorbReadMode};
use crab_coordination::read_retention_runtime::RetainedRead;
use crab_metadata::{
    capsule_protocol::{PointerCatalog, PointerCatalogLookup},
    file_index_lookup::SharedFileIndexLookup,
};
use crab_types::pointer::Pointer;
use crab_xet::hash::MerkleHash;
use tokio::sync::{Mutex, OnceCell};
use tokio_util::sync::CancellationToken;

use super::{
    ReadRuntimeBuilder, ReadStoreLayout, ReconstructionStream, ReconstructionWork, ShardHydrator,
};
use crate::store_client::ProjectionFile;
use crate::{ReadError, Result};

const PROJECTION_FILES: usize = 64;
type ProjectionBinding = Arc<OnceCell<Arc<ProjectionFile>>>;

/// Identifies stored file content from a caller-verified Git pointer blob.
pub struct ArtifactPointer(Pointer);

impl ArtifactPointer {
    /// Parse the pointer bytes selected by the caller's Git path authorization.
    pub fn parse(data: &[u8]) -> Result<Self> {
        Ok(Self(Pointer::parse(data)?))
    }

    /// Logical size declared by the pointer.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.0.size
    }

    /// Full-file content identity declared by the pointer.
    #[must_use]
    pub fn hash(&self) -> blake3::Hash {
        blake3::Hash::from_bytes(self.0.file_hash)
    }

    /// Verify that the selected catalog authorizes the exact file and size.
    pub async fn bind(
        self,
        layout: ReadStoreLayout,
        catalog: PointerCatalogLookup,
    ) -> Result<CapturedArtifact> {
        let hash = MerkleHash::from(self.0.file_hash);
        let (_, size) = select_file(&layout, &catalog, hash).await?;
        self.verify_size(hash, size)?;
        Ok(CapturedArtifact {
            pointer: self.0,
            layout,
            catalog,
        })
    }

    fn verify_size(&self, hash: MerkleHash, size: u64) -> Result<()> {
        if size != self.size() {
            return Err(ReadError::CorruptObject {
                path: hash.hex(),
                reason: "committed pointer and catalog file sizes differ".into(),
            });
        }
        Ok(())
    }
}

async fn select_file(
    layout: &ReadStoreLayout,
    catalog: &PointerCatalogLookup,
    hash: MerkleHash,
) -> Result<(PointerCatalog, u64)> {
    let key = hash.hex();
    let selected = catalog
        .files(layout.store(), std::slice::from_ref(&key))
        .await?;
    let size = selected
        .files()
        .get(&key)
        .ok_or(ReadError::UnauthorizedObject)?
        .size();
    Ok((selected, size))
}

/// A file whose pointer is bound to its captured repository catalog.
pub struct CapturedArtifact {
    pointer: Pointer,
    layout: ReadStoreLayout,
    catalog: PointerCatalogLookup,
}

impl CapturedArtifact {
    /// Catalog to pin in the caller's read retention claim before streaming.
    #[must_use]
    pub fn catalog(&self) -> &PointerCatalogLookup {
        &self.catalog
    }

    /// Prepare a retained range and its cleanup worker on a blocking runtime thread.
    ///
    /// The caller supplies private staging for cache metadata and retains it until
    /// the worker completes. The transfer keeps no persistent payload cache.
    pub fn prepare_range(
        self,
        cache: &Path,
        retained: RetainedRead,
        range: Range<u64>,
        cancel: &CancellationToken,
    ) -> Result<(ReconstructionStream, ReconstructionWork)> {
        let hydrator = artifact_hydrator(&self.layout, cache, retained, None)?;
        let lookup = SharedFileIndexLookup::for_pointer_catalog(self.layout, self.catalog);
        hydrator.prepare_captured_range_stream(
            &self.pointer,
            range,
            Some(lookup),
            cancel,
            XorbReadMode::SelectiveCdn,
        )
    }
}

fn artifact_hydrator(
    layout: &ReadStoreLayout,
    cache: &Path,
    retained: RetainedRead,
    shared_ranges: Option<(Arc<VerifiedXorbCache>, [u8; 32])>,
) -> Result<ShardHydrator> {
    let local = crab_cache::LocalCache::with_limits(cache.to_owned(), 0_u64, Some(0));
    let mut store = CachingStore::new_with_local_cache(
        layout.store().clone(),
        CacheConfig::default(),
        Arc::new(local),
    )?;
    if let Some((cache, namespace)) = shared_ranges {
        store = store.with_verified_xorb_cache(cache, namespace);
    }
    Ok(ReadRuntimeBuilder::new(store, layout.clone(), 4)
        .build()?
        .with_read_retention(retained))
}

/// Shared catalog and hydrator for bounded, verified projections from the origin.
pub struct ProjectionSession {
    layout: ReadStoreLayout,
    catalog: PointerCatalogLookup,
    hydrator: ShardHydrator,
    files: Mutex<VecDeque<(MerkleHash, ProjectionBinding)>>,
}

impl ProjectionSession {
    /// Open a projection session on a blocking thread.
    ///
    /// Retain this catalog in the supplied claim and keep private staging and
    /// its capacity reservation until all reconstruction workers finish.
    pub fn new(
        layout: ReadStoreLayout,
        catalog: PointerCatalogLookup,
        cache: &Path,
        retained: RetainedRead,
        shared_ranges: Option<(Arc<VerifiedXorbCache>, [u8; 32])>,
    ) -> Result<Self> {
        let hydrator = artifact_hydrator(&layout, cache, retained, shared_ranges)?;
        Ok(Self {
            layout,
            catalog,
            hydrator,
            files: Mutex::default(),
        })
    }

    /// Verify that the retained catalog contains the caller's authorized pointer and size.
    pub async fn bind(
        &self,
        pointer: ArtifactPointer,
        cancel: &CancellationToken,
    ) -> Result<ProjectedArtifact> {
        let hash = MerkleHash::from(pointer.0.file_hash);
        let file = crate::read_retention::read(
            self.hydrator.retention.as_ref(),
            cancel,
            |_, cancel| async move {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => Err(ReadError::Cancelled),
                    result = async {
                        self.layout.store().check_read_authority().await?;
                        self.bind_file(hash).await
                    } => result,
                }
            },
        )
        .await?;
        pointer.verify_size(hash, file.size())?;
        let mut hydrator = self.hydrator.clone();
        hydrator.projection_file = Some(file);
        Ok(ProjectedArtifact {
            pointer: pointer.0,
            hydrator,
        })
    }

    async fn bind_file(&self, hash: MerkleHash) -> Result<Arc<ProjectionFile>> {
        let binding = {
            let mut files = self.files.lock().await;
            let recent = files
                .iter()
                .position(|(key, _)| *key == hash)
                .and_then(|index| files.remove(index));
            let (_, binding) = recent.unwrap_or_else(|| (hash, Arc::new(OnceCell::new())));
            files.push_front((hash, Arc::clone(&binding)));
            files.truncate(PROJECTION_FILES);
            binding
        };
        // Only immutable evidence is shared. Every waiter owns retention and
        // cancellation, and a cancelled initializer leaves the cell retryable.
        binding
            .get_or_try_init(|| async {
                let (selected, size) = select_file(&self.layout, &self.catalog, hash).await?;
                Ok(Arc::new(ProjectionFile::new(hash, size, &selected)?))
            })
            .await
            .cloned()
    }
}

/// File bound to a retained catalog for repeated verified byte ranges.
pub struct ProjectedArtifact {
    pointer: Pointer,
    hydrator: ShardHydrator,
}

impl ProjectedArtifact {
    /// Prepare an exact byte range and the worker that verifies and delivers it.
    ///
    /// Drive the worker through cleanup and consume the stream through EOF.
    /// Each worker checks live read authority while using the captured binding.
    pub fn prepare_range(
        &self,
        range: Range<u64>,
        cancel: &CancellationToken,
    ) -> Result<(ReconstructionStream, ReconstructionWork)> {
        self.hydrator.prepare_captured_range_stream(
            &self.pointer,
            range,
            None,
            cancel,
            XorbReadMode::ReadOnlyRanges,
        )
    }
}
