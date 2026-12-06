use std::{ops::Range, path::Path, sync::Arc};

use crab_cache_store::{CacheConfig, CachingStore, VerifiedXorbCache, XorbReadMode};
use crab_coordination::read_retention_runtime::RetainedRead;
use crab_metadata::{
    capsule_protocol::PointerCatalogLookup, file_index_lookup::SharedFileIndexLookup,
};
use crab_types::pointer::Pointer;
use crab_xet::hash::MerkleHash;
use tokio_util::sync::CancellationToken;

use super::{
    ReadRuntimeBuilder, ReadStoreLayout, ReconstructionStream, ReconstructionWork, ShardHydrator,
};
use crate::{ReadError, Result};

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
        self.verify(&layout, &catalog).await?;
        Ok(CapturedArtifact {
            pointer: self.0,
            layout,
            catalog,
        })
    }

    async fn verify(&self, layout: &ReadStoreLayout, catalog: &PointerCatalogLookup) -> Result<()> {
        let key = MerkleHash::from(self.0.file_hash).hex();
        let files = catalog
            .files(layout.store(), std::slice::from_ref(&key))
            .await?;
        let binding = files
            .files()
            .get(&key)
            .ok_or(ReadError::UnauthorizedObject)?;
        if binding.size() != self.size() {
            return Err(ReadError::CorruptObject {
                path: key,
                reason: "committed pointer and catalog file sizes differ".into(),
            });
        }
        Ok(())
    }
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
            lookup,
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
    catalog: Arc<PointerCatalogLookup>,
    hydrator: ShardHydrator,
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
            catalog: Arc::new(catalog),
            hydrator,
        })
    }

    /// Verify that the retained catalog contains the caller's authorized pointer and size.
    pub async fn bind(self: &Arc<Self>, pointer: ArtifactPointer) -> Result<ProjectedArtifact> {
        pointer.verify(&self.layout, &self.catalog).await?;
        Ok(ProjectedArtifact {
            pointer: pointer.0,
            session: Arc::clone(self),
        })
    }
}

/// File bound to a retained catalog for repeated verified byte ranges.
pub struct ProjectedArtifact {
    pointer: Pointer,
    session: Arc<ProjectionSession>,
}

impl ProjectedArtifact {
    /// Prepare an exact byte range and the worker that verifies and delivers it.
    ///
    /// Drive the worker through cleanup and consume the stream through EOF.
    /// Each worker owns its lookup session and closes it independently.
    pub fn prepare_range(
        &self,
        range: Range<u64>,
        cancel: &CancellationToken,
    ) -> Result<(ReconstructionStream, ReconstructionWork)> {
        let session = &self.session;
        let lookup = SharedFileIndexLookup::for_pointer_catalog(
            session.layout.clone(),
            Arc::clone(&session.catalog),
        );
        session.hydrator.prepare_captured_range_stream(
            &self.pointer,
            range,
            lookup,
            cancel,
            XorbReadMode::ReadOnlyRanges,
        )
    }
}
