//! Imported ordinary Git content needs authenticated intent, never a missing-payload fallback.

use super::*;
use crab_git::incoming_pack::BaseObject;
use crab_git::pointer_detect::PointerKind;
use crab_metadata::capsule_protocol::PointerCatalog;
use crab_remote_git::{OperationContext, OperationKind, RemoteGitRepository};

pub(super) struct SourceIntent<G> {
    pub(super) graph: G,
    roots: Vec<ObjectId>,
    candidates: BTreeMap<ObjectId, u64>,
    retained: BTreeSet<ObjectId>,
    managed: BTreeSet<ObjectId>,
    repository: Option<RemoteGitRepository>,
    visibility: Option<crab_metadata::git_visibility::GitVisibilityIndex>,
    cancellation: CancellationToken,
}

impl<G> SourceIntent<G> {
    pub(super) fn new(graph: G, roots: Vec<ObjectId>, cancellation: CancellationToken) -> Self {
        Self {
            graph,
            roots,
            candidates: BTreeMap::new(),
            retained: BTreeSet::new(),
            managed: BTreeSet::new(),
            repository: None,
            visibility: None,
            cancellation,
        }
    }

    pub(super) fn with_committed(
        mut self,
        repository: RemoteGitRepository,
        visibility: crab_metadata::git_visibility::GitVisibilityIndex,
        literals: BTreeMap<String, u64>,
    ) -> Result<Self, ImportError> {
        self.repository = Some(repository);
        self.visibility = Some(visibility);
        for (oid, size) in literals {
            let oid = object_id(&oid)?;
            self.retained.insert(oid);
            self.candidates.insert(oid, size);
        }
        Ok(self)
    }

    pub(super) fn delta_catalog(&self) -> Result<PointerCatalog, ImportError> {
        let mut catalog = PointerCatalog::new();
        for (oid, size) in &self.candidates {
            if !self.retained.contains(oid) {
                catalog.insert_literal(oid.to_string(), *size)?;
            }
        }
        Ok(catalog)
    }

    pub(super) fn catalog(&self) -> Result<PointerCatalog, ImportError> {
        let mut catalog = PointerCatalog::new();
        for (oid, size) in &self.candidates {
            if self.managed.contains(oid) {
                return Err(ImportError::NativePointer(*oid));
            }
            catalog.insert_literal(oid.to_string(), *size)?;
        }
        Ok(catalog)
    }
}

impl<G: Admit> Admit for SourceIntent<G> {
    fn admit(&mut self, oid: ObjectId, kind: Kind, data: &[u8]) -> Result<(), SinkError> {
        self.graph.admit(oid, kind, data)?;
        if kind == Kind::Blob && matches!(crab_git::classify(data), PointerKind::Crab(_)) {
            if self
                .candidates
                .insert(oid, data.len() as u64)
                .is_some_and(|size| size != data.len() as u64)
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "literal Git blob length differs from authenticated catalog",
                )
                .into());
            }
        }
        Ok(())
    }

    fn complete(
        &mut self,
        read: &mut dyn FnMut(&ObjectId) -> Result<Option<BaseObject>, SinkError>,
    ) -> Result<(), SinkError> {
        let handle = tokio::runtime::Handle::current();
        let operation = self
            .repository
            .as_ref()
            .map(|repository| {
                handle.block_on(repository.operation(OperationKind::Repository, &self.cancellation))
            })
            .transpose()?;
        let result = self.inspect(read, operation.as_ref(), &handle);
        if let Some(operation) = operation {
            // Origin workers and their read authority must drain before import leases release.
            let close = handle.block_on(operation.finish(Ok(())));
            if result.is_ok() {
                close?;
            } else if let Err(error) = close {
                tracing::warn!(error = %error, "import intent reader cleanup failed");
            }
        }
        result
    }
}

impl<G> SourceIntent<G> {
    fn inspect(
        &mut self,
        read: &mut dyn FnMut(&ObjectId) -> Result<Option<BaseObject>, SinkError>,
        operation: Option<&OperationContext>,
        handle: &tokio::runtime::Handle,
    ) -> Result<(), SinkError> {
        self.managed = crab_git::pointer_intent::managed_blobs(
            &self.roots,
            &self.candidates.keys().copied().collect(),
            SYNC_GRAPH,
            &mut |oid| {
                if let Some(object) = read(oid)? {
                    return Ok(Some(object));
                }
                let Some(operation) = operation else {
                    return Ok(None);
                };
                let bytes: &[u8; 20] = oid.as_bytes().try_into()?;
                let visible = self.visibility.as_ref().is_some_and(|visibility| {
                    visibility.contains_for_refs(
                        self.repository.as_ref().into_iter().flat_map(|repository| {
                            repository
                                .refs()
                                .entries
                                .iter()
                                .map(|reference| reference.name.as_str())
                        }),
                        bytes,
                    )
                });
                if !visible {
                    return Ok(None);
                }
                match handle.block_on(operation.read_object(*oid)) {
                    Ok(object) => Ok(Some(BaseObject {
                        kind: object.kind,
                        data: object.data.to_vec(),
                    })),
                    Err(crab_remote_git::Error::ObjectNotFound { .. }) => Ok(None),
                    Err(error) => Err(Box::new(error) as SinkError),
                }
            },
            &mut |oid, _kind| {
                let bytes: &[u8; 20] = oid.as_bytes().try_into()?;
                // Only immutable captured visibility admits a history boundary;
                // retained physical pack objects cannot prune intent inspection.
                Ok(self.visibility.as_ref().is_some_and(|visibility| {
                    visibility.contains_for_refs(
                        self.repository.as_ref().into_iter().flat_map(|repository| {
                            repository
                                .refs()
                                .entries
                                .iter()
                                .map(|reference| reference.name.as_str())
                        }),
                        bytes,
                    )
                }))
            },
            || self.cancellation.is_cancelled(),
        )?;
        for oid in self
            .candidates
            .keys()
            .filter(|oid| !self.retained.contains(*oid))
        {
            let hash: &[u8; 20] = oid.as_bytes().try_into()?;
            if self.visibility.as_ref().is_some_and(|visibility| {
                visibility.contains_for_refs(
                    self.repository.as_ref().into_iter().flat_map(|repository| {
                        repository
                            .refs()
                            .entries
                            .iter()
                            .map(|reference| reference.name.as_str())
                    }),
                    hash,
                )
            }) {
                return Err(Box::new(ImportError::Git(
                    "source literal Git intent conflicts with ambiguous destination-visible content".to_owned(),
                )));
            }
        }
        Ok(())
    }
}

pub(super) fn dependencies<'a>(
    dependencies: impl IntoIterator<Item = &'a crab_git::receive_plan::PointerDependency>,
    catalog: &PointerCatalog,
) -> Vec<crab_git::receive_plan::PointerDependency> {
    dependencies
        .into_iter()
        .filter(|dependency| {
            !catalog
                .literals()
                .contains_key(&dependency.blob.to_string())
        })
        .map(|dependency| crab_git::receive_plan::PointerDependency {
            blob: dependency.blob,
            git_size: dependency.git_size,
            pointer: dependency.pointer.clone(),
        })
        .collect()
}

pub(super) fn section(catalog: &PointerCatalog) -> Result<Option<CapsuleSection>, ImportError> {
    if catalog.is_empty() {
        return Ok(None);
    }
    Ok(Some(CapsuleSection::new(
        CapsuleSectionKind::CatalogDelta,
        catalog.encode()?,
    )))
}
