use super::*;
#[cfg(feature = "storage")]
use crate::capsule_protocol::pointer::object::CatalogPages;
use crate::capsule_protocol::pointer::object::{Descriptor, MAX_DESCRIPTOR_BYTES};
use std::collections::BTreeMap;

/// Authenticated roots and identity of an immutable object-paged checkpoint catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointCatalog {
    hash: String,
    bytes: u64,
    pages: Descriptor,
}

impl CheckpointCatalog {
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// Return the descriptor byte length admitted during repository opening.
    #[must_use]
    pub const fn encoded_bytes(&self) -> u64 {
        self.bytes
    }

    fn new(pages: Descriptor) -> Result<Self> {
        let body = pages.encode()?;
        Ok(Self {
            hash: blake3::hash(&body).to_hex().to_string(),
            bytes: body.len() as u64,
            pages,
        })
    }

    pub(super) fn validate(&self) -> Result<()> {
        validate_content_hash(&self.hash, "checkpoint catalog", "layered checkpoint")?;
        let body = self.pages.encode()?;
        if self.bytes == 0
            || self.bytes > MAX_DESCRIPTOR_BYTES
            || body.len() as u64 != self.bytes
            || blake3::hash(&body).to_hex().as_str() != self.hash
        {
            return Err(corrupt(
                "checkpoint catalog descriptor differs from its commitment",
            ));
        }
        Ok(())
    }

    #[cfg(feature = "storage")]
    pub(in crate::capsule_protocol) fn reader(
        &self,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
    ) -> Result<CatalogPages> {
        self.validate()?;
        let identity = super::super::pointer::hash(&self.hash)?;
        CatalogPages::new(
            layout.capsule_catalog_prefix(),
            self.pages.clone(),
            identity,
            self.bytes,
        )
    }

    /// Capture selected lookups from this durable immutable catalog.
    ///
    /// The caller protects the root and its dependencies against GC. Each query
    /// uses the supplied aggregate encoded-page budget and bounded parsed cache.
    #[cfg(feature = "storage")]
    pub fn lookup(
        &self,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
        maximum: u64,
    ) -> Result<super::super::PointerCatalogLookup> {
        Ok(super::super::PointerCatalogLookup::checkpoint(
            std::sync::Arc::new(self.reader(layout)?),
            maximum,
        ))
    }
}

/// Source of the complete catalog embedded or retained by checkpoint publication.
#[derive(Clone)]
pub enum CatalogInput {
    /// Build immutable catalog pages from validated logical entries.
    New(PointerCatalog),
    /// Retain a validated, caller-protected immutable catalog root.
    Durable(Option<Box<CheckpointCatalog>>),
}

pub(super) struct PreparedCatalog {
    pub(super) source: Option<CheckpointCatalog>,
    pub(super) objects: BTreeMap<[u8; 32], Bytes>,
}

impl CatalogInput {
    pub(super) fn prepare(self) -> Result<PreparedCatalog> {
        let catalog = match self {
            Self::New(catalog) => catalog,
            Self::Durable(source) => {
                if let Some(source) = &source {
                    source.validate()?;
                }
                return Ok(PreparedCatalog {
                    source: source.map(|source| *source),
                    objects: BTreeMap::new(),
                });
            }
        };
        if catalog.is_empty() {
            return Ok(PreparedCatalog {
                source: None,
                objects: BTreeMap::new(),
            });
        }
        let (pages, objects) = Descriptor::build(&catalog)?;
        Ok(PreparedCatalog {
            source: Some(CheckpointCatalog::new(pages)?),
            objects,
        })
    }
}

#[cfg(feature = "storage")]
async fn publish_objects(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    objects: &BTreeMap<[u8; 32], Bytes>,
) -> Result<()> {
    for (identity, body) in objects {
        if blake3::hash(body).as_bytes() != identity {
            return Err(corrupt("pending catalog object identity differs"));
        }
        let identity = blake3::Hash::from_bytes(*identity).to_hex().to_string();
        layout
            .store()
            .put_if_absent_verified(&layout.capsule_catalog_path(&identity), body.clone())
            .await?;
    }
    Ok(())
}

impl LayeredCheckpoint {
    /// Capture the authenticated checkpoint identity, including footer-only readers.
    pub fn pointer(&self) -> Result<super::super::CheckpointPointer> {
        let mut pointer = super::super::CheckpointPointer::new_layered(
            self.hash(),
            self.object_size,
            self.control_offset(),
            self.control_size(),
            self.footer_hash(),
            self.covered_generation(),
            self.covered_root_digest(),
            self.pack_count()?,
            self.object_count()?,
        )?;
        pointer.format = self.footer.version;
        pointer.ref_heads = self.footer.ref_heads.clone();
        super::super::root::validate_checkpoint_pointer(&pointer)?;
        Ok(pointer)
    }

    /// Return the checkpoint and root-descriptor bytes admitted when opening a view.
    pub fn encoded_metadata_bytes(&self) -> Result<u64> {
        self.object_size
            .checked_add(self.catalog().map_or(0, CheckpointCatalog::encoded_bytes))
            .ok_or_else(|| corrupt("checkpoint dependency size overflows"))
    }

    /// Return all locally prepared immutable bytes before publication admission.
    pub fn publication_metadata_bytes(&self) -> Result<u64> {
        if self.catalog_objects.is_empty() {
            return self.encoded_metadata_bytes();
        }
        self.catalog_objects
            .values()
            .try_fold(self.object_size, |bytes, body| {
                bytes
                    .checked_add(body.len() as u64)
                    .ok_or_else(|| corrupt("prepared catalog byte count overflows"))
            })
    }

    #[must_use]
    pub fn catalog(&self) -> Option<&CheckpointCatalog> {
        self.footer.catalog.as_ref()
    }

    /// Verify and persist every newly prepared catalog object before its checkpoint.
    ///
    /// Retained roots must already be durable; the caller retains its GC fence
    /// until the replacement root becomes visible.
    #[cfg(feature = "storage")]
    pub async fn publish_catalog(
        &self,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
    ) -> Result<()> {
        if let Some(source) = &self.footer.catalog
            && !self.catalog_objects.is_empty()
        {
            let objects = &self.catalog_objects;
            source.validate()?;
            let identity = super::super::pointer::hash(&source.hash)?;
            let body = objects
                .get(&identity)
                .ok_or_else(|| corrupt("pending catalog has no root descriptor"))?;
            if Descriptor::decode(body)? != source.pages {
                return Err(corrupt("pending catalog roots differ"));
            }
            publish_objects(layout, objects).await?;
        }
        Ok(())
    }

    /// Materialize the authenticated catalog with one aggregate page budget.
    #[cfg(feature = "storage")]
    pub async fn pointer_catalog_from_store(
        &self,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
        maximum_bytes: u64,
    ) -> Result<PointerCatalog> {
        let Some(source) = self.catalog() else {
            return Ok(PointerCatalog::new());
        };
        source
            .reader(layout)?
            .full(
                layout.store(),
                &mut crate::pages::PageWork::new(maximum_bytes, 0),
            )
            .await
    }

    /// Authenticate catalog objects and their encoded sizes for maintenance.
    #[cfg(feature = "storage")]
    pub async fn catalog_objects(
        &self,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
        maximum_bytes: u64,
    ) -> Result<Vec<(object_store::path::Path, u64)>> {
        let Some(source) = self.catalog() else {
            return Ok(Vec::new());
        };
        source
            .reader(layout)?
            .inspected_objects(&layout.store().clone().without_cdn_route(), maximum_bytes)
            .await
    }
}

/// Fold selected ordered deltas into a durable catalog without scanning unrelated pages.
///
/// The caller must retain its captured root and hold its publication GC fence.
/// New immutable pages and the descriptor are verified before this returns.
#[cfg(feature = "storage")]
pub async fn fold_checkpoint_catalog(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    existing: Option<&CheckpointCatalog>,
    deltas: &[PointerCatalog],
    maximum_bytes: u64,
) -> Result<Option<CheckpointCatalog>> {
    if deltas.iter().all(PointerCatalog::is_empty) {
        return Ok(existing.cloned());
    }
    let Some(existing) = existing else {
        super::super::pointer::admit_catalog_rows(deltas, maximum_bytes)?;
        let mut assembly = super::super::PointerCatalogAssembly::new(PointerCatalog::new());
        for delta in deltas {
            assembly.apply(delta)?;
        }
        let prepared = CatalogInput::New(assembly.finish()?).prepare()?;
        if !prepared.objects.is_empty() {
            let objects = &prepared.objects;
            let bytes = objects.values().try_fold(0u64, |bytes, body| {
                bytes
                    .checked_add(body.len() as u64)
                    .ok_or_else(|| corrupt("pending catalog byte count overflows"))
            })?;
            if bytes > maximum_bytes {
                return Err(MetadataError::CheckpointSize {
                    bytes,
                    maximum: maximum_bytes,
                });
            }
            publish_objects(layout, objects).await?;
        }
        return Ok(prepared.source);
    };
    let mut work = crate::pages::PageWork::new(maximum_bytes, 0);
    // A durable checkpoint can retain only pages proved present at the origin.
    let origin = layout.store().clone().without_cdn_route();
    let descriptor = existing
        .reader(layout)?
        .apply(&origin, deltas, &mut work)
        .await?;
    if descriptor == existing.pages {
        return Ok(Some(existing.clone()));
    }
    let source = CheckpointCatalog::new(descriptor)?;
    let body = source.pages.encode()?;
    work.admit_object(*blake3::hash(&body).as_bytes(), body.len() as u64)?;
    layout
        .store()
        .put_if_absent_verified(&layout.capsule_catalog_path(&source.hash), body)
        .await?;
    Ok(Some(source))
}

/// Union two durable catalogs, retaining newer file bindings and immutable descriptors.
///
/// Both complete physical closures and every merge batch share one byte budget.
/// Recipe maps are never materialized; unchanged subtrees retain their identities.
/// Missing/corrupt inputs, descriptor/size conflicts and exhausted encoded or
/// logical-work budgets return errors. The caller holds GC admission until the replacement checkpoint becomes visible.
/// External shard/xorb bodies and final file bytes require separate verification.
#[cfg(feature = "storage")]
pub async fn merge_checkpoint_catalogs(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    older: Option<&CheckpointCatalog>,
    newer: Option<&CheckpointCatalog>,
    maximum_bytes: u64,
) -> Result<Option<CheckpointCatalog>> {
    let mut work = crate::pages::PageWork::new(maximum_bytes, 0);
    let origin = layout.store().clone().without_cdn_route();
    let older_reader = older.map(|source| source.reader(layout)).transpose()?;
    let newer_reader = newer.map(|source| source.reader(layout)).transpose()?;
    if let Some(reader) = &older_reader {
        reader.verify(&origin, &mut work).await?;
    }
    if let Some(reader) = &newer_reader
        && older != newer
    {
        reader.verify(&origin, &mut work).await?;
    }
    let (Some(older_reader), Some(newer_reader)) = (older_reader, newer_reader) else {
        return Ok(newer.or(older).cloned());
    };
    if older == newer {
        return Ok(newer.cloned());
    }
    let descriptor = older_reader
        .merge(&origin, &newer_reader, &mut work)
        .await?;
    if newer.is_some_and(|source| descriptor == source.pages) {
        return Ok(newer.cloned());
    }
    if older.is_some_and(|source| descriptor == source.pages) {
        return Ok(older.cloned());
    }
    let source = CheckpointCatalog::new(descriptor)?;
    let body = source.pages.encode()?;
    work.admit_object(*blake3::hash(&body).as_bytes(), body.len() as u64)?;
    layout
        .store()
        .put_if_absent_verified(&layout.capsule_catalog_path(&source.hash), body)
        .await?;
    Ok(Some(source))
}

#[cfg(all(test, feature = "storage"))]
#[path = "catalog_tests.rs"]
mod tests;

#[cfg(all(test, feature = "storage"))]
#[path = "catalog_merge_tests.rs"]
mod merge_tests;
